// made for the narrow Inmarsat forward bearer (F80T1Q4B)
//! Decoder for the forward broadcast BCtPDU of the narrow bearer, per the
//! ASN.1 of ETSI TS 102 744-3-1 Annex A, reverse-engineered and validated on
//! real CRC-valid captures.
//!
//! Layout (unaligned, but every field lands byte-aligned here):
//! - FwdBCtPDUHeader, broadcast: 16 bits = `0xC9` (sdu-follows=1, length-
//!   present=1, addr-type=00 broadcast, comsig-or-ext-addr=1, com-sig-type=001
//!   information) then a length octet.
//! - then a list of `BCtSDU`, each byte-aligned:
//!   short: 1 octet = follows(1) ext-length(0) s-type(3) s-length(3);
//!   payload = s-length+1 octets;
//!   long: 2 octets = follows(1) ext-length(1) sdu-type(6) length(8);
//!   payload = length+1 octets.
//!   the list ends when `follows` is 0.
//! - 2-octet CRC-16/X.25 (already verified by the reassembler).
//!
//! Validated: on 1007 real PDUs, 1006 walk exactly to the CRC; the 137
//! BulletinBoard SDUs all decode to a constant rnc-id=27, net-ver=2,
//! spot-beam-id=13 with frame-no spanning 2..4063 — the static fields are
//! constant across independent broadcasts, which confirms the alignment.

/// To-mobile BCtSDU signalling type (short s-type 0..7 and long sdu-type 0..63).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SduType {
    ConnPdu,
    BulletinBoard,
    ReturnSchedule,
    StatusAckList,
    SpecificAvpList,
    AvpList,
    SpotBeamMap,
    BearerTables,
    GpsEphemeris,
    SystemInfoIndex,
    BearerTableUpdate,
    Other(u8),
}
impl SduType {
    pub fn from_code(c: u8) -> Self {
        match c {
            0 => Self::ConnPdu,
            1 => Self::BulletinBoard,
            2 => Self::ReturnSchedule,
            3 => Self::StatusAckList,
            6 => Self::SpecificAvpList,
            7 => Self::AvpList,
            8 => Self::SpotBeamMap,
            9 => Self::BearerTables,
            10 => Self::GpsEphemeris,
            12 => Self::SystemInfoIndex,
            13 => Self::BearerTableUpdate,
            other => Self::Other(other),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::ConnPdu => "conn-pdu",
            Self::BulletinBoard => "bulletin-board",
            Self::ReturnSchedule => "return-schedule",
            Self::StatusAckList => "status-ack-list",
            Self::SpecificAvpList => "specific-avp-list",
            Self::AvpList => "avp-list",
            Self::SpotBeamMap => "spot-beam-map",
            Self::BearerTables => "bearer-tables",
            Self::GpsEphemeris => "gps-ephemeris",
            Self::SystemInfoIndex => "system-info-index",
            Self::BearerTableUpdate => "bearer-table-update",
            Self::Other(_) => "other",
        }
    }
}

/// One SDU within a PDU: its type and payload bytes.
pub struct Sdu {
    pub kind: SduType,
    pub long: bool,
    pub payload: Vec<u8>,
}

/// A BulletinBoard SDU's fixed fields, plus its AVP tag/value pairs.
#[derive(Clone, Debug, Default)]
pub struct Bulletin {
    pub rnc_id: u8,
    pub net_ver: u8,
    pub frame_no: u16,
    pub spot_beam_present: bool,
    pub f_bearer: u8,
    pub bct_id: u8,
    pub spot_beam_id: Option<u8>,
    /// (avp-type (tag>>3), value bytes) for each AVP in bb-avp-list.
    pub avps: Vec<(u8, Vec<u8>)>,
}

/// One block's forward coding-rate offset, from a fwd-bearer-code-rate AVP.
#[derive(Clone, Copy, Debug)]
pub struct BlockRate {
    pub block: u8,
    pub code_rate: i8,
    pub mod_index_increase: u8,
}

impl Bulletin {
    /// Decode the fwd-bearer-code-rate AVP (type 18), if present: one octet per
    /// block, `[mod-index-increase:1][block-num:3][code-rate:4 signed]`.
    pub fn code_rates(&self) -> Option<Vec<BlockRate>> {
        let (_, v) = self.avps.iter().find(|(t, _)| *t == 18)?;
        Some(
            v.iter()
                .map(|&o| {
                    let cr = (o & 0xf) as i8;
                    BlockRate {
                        mod_index_increase: o >> 7,
                        block: (o >> 4) & 7,
                        code_rate: if cr >= 8 { cr - 16 } else { cr },
                    }
                })
                .collect(),
        )
    }
}

#[inline]
fn bits(b: &[u8], pos: usize, w: usize) -> u32 {
    let mut v = 0u32;
    for k in 0..w {
        let bit = pos + k;
        v = (v << 1) | ((b[bit >> 3] >> (7 - (bit & 7))) & 1) as u32;
    }
    v
}

/// Walk the BCtSDU list of a broadcast FwdBCtPDU (header octet must be 0xC9).
/// `pdu` includes the 2-octet CRC. Returns the SDUs, or None if the walk does
/// not land exactly on the CRC (a sign of a different header or a bit error).
pub fn decode_pdu(pdu: &[u8]) -> Option<Vec<Sdu>> {
    if pdu.len() < 4 || pdu[0] != 0xC9 {
        return None;
    }
    let end = pdu.len() - 2; // before the CRC
    let mut q = 2; // 16-bit broadcast header
    let mut out = Vec::new();
    while q < end {
        let b = pdu[q];
        let follows = b >> 7;
        let long = (b >> 6) & 1 == 1;
        let (code, plen, hdr) = if long {
            if q + 1 >= end {
                return None;
            }
            (b & 0x3f, pdu[q + 1] as usize + 1, 2)
        } else {
            ((b >> 3) & 7, (b & 7) as usize + 1, 1)
        };
        let start = q + hdr;
        if start + plen > end {
            return None;
        }
        out.push(Sdu {
            kind: SduType::from_code(code),
            long,
            payload: pdu[start..start + plen].to_vec(),
        });
        q = start + plen;
        if follows == 0 {
            break;
        }
    }
    if q == end { Some(out) } else { None }
}

/// Decode a BulletinBoard SDU payload (the bytes after its long SDU header).
pub fn decode_bulletin(pay: &[u8]) -> Option<Bulletin> {
    if pay.len() * 8 < 32 {
        return None;
    }
    let sb = bits(pay, 24, 1) == 1;
    let mut bb = Bulletin {
        rnc_id: bits(pay, 0, 8) as u8,
        net_ver: bits(pay, 8, 4) as u8,
        frame_no: bits(pay, 12, 12) as u16,
        spot_beam_present: sb,
        f_bearer: bits(pay, 25, 3) as u8,
        bct_id: bits(pay, 28, 4) as u8,
        spot_beam_id: if sb {
            Some(bits(pay, 32, 8) as u8)
        } else {
            None
        },
        avps: Vec::new(),
    };
    // bb-avp-list: byte-aligned after the fixed fields, runs to end of payload.
    let mut q = if sb { 5 } else { 4 };
    while q < pay.len() {
        let tag = pay[q];
        let ln = (tag & 7) as usize + 1;
        if q + 1 + ln > pay.len() {
            break;
        }
        bb.avps.push((tag >> 3, pay[q + 1..q + 1 + ln].to_vec()));
        q += 1 + ln;
    }
    Some(bb)
}

/// One spot beam from a SpotBeamMap: its id and coverage polygon as
/// (latitude, longitude) degrees.
#[derive(Clone, Debug)]
pub struct SpotBeam {
    pub id: u8,
    pub vertices: Vec<(f32, f32)>,
}

/// Decode a SpotBeamMap SDU payload (the bytes after its long SDU header).
/// Layout: version(8) total-spots(8) map-number(8), then a list of
/// SpotBeamInfo = id(8) flags(8) n-vertices(8) then n 16-bit vertices.
/// A vertex `v` decodes to lat = v/360 - 90, lon = v%360 - 180.
pub fn decode_spot_beam_map(pay: &[u8]) -> Option<Vec<SpotBeam>> {
    if pay.len() < 3 {
        return None;
    }
    let mut q = 3; // version, total-spots, map-number
    let mut beams = Vec::new();
    while q + 3 <= pay.len() {
        let id = pay[q];
        let nv = pay[q + 2] as usize;
        q += 3;
        if q + 2 * nv > pay.len() {
            return None;
        }
        let vertices = (0..nv)
            .filter_map(|k| {
                let v = ((pay[q + 2 * k] as u32) << 8) | pay[q + 2 * k + 1] as u32;
                // None for the reserved values (clause 5.4.10.3.4)
                crate::layers::beams::vertex(v).map(|(lat, lon)| (lat as f32, lon as f32))
            })
            .collect();
        q += 2 * nv;
        beams.push(SpotBeam { id, vertices });
    }
    if q == pay.len() { Some(beams) } else { None }
}

/// One entry of a StatusAckList SDU: an acknowledgement of a return-link
/// bearer, by sequence number and translated bearer-connection id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusAck {
    pub seq: u8,   // SequenceNumber, 0..15
    pub tbcn: u16, // TranslatedBearerConnectionID, 0..4095
}

/// Decode a StatusAckList SDU payload: a packed array of StatusAck, each a
/// 16-bit word seq(4) | tbcn-id(12). The element count is implicit in the
/// payload length, so the payload must be an even number of octets.
pub fn decode_status_ack_list(pay: &[u8]) -> Option<Vec<StatusAck>> {
    if pay.is_empty() || !pay.len().is_multiple_of(2) {
        return None;
    }
    Some(
        pay.as_chunks::<2>()
            .0
            .iter()
            .map(|w| {
                let v = ((w[0] as u16) << 8) | w[1] as u16;
                StatusAck {
                    seq: (v >> 12) as u8,
                    tbcn: v & 0x0FFF,
                }
            })
            .collect(),
    )
}

/// One attribute-value pair from an AVPList (or a bulletin's AVP list): the
/// 5-bit compact type and its value octets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Avp {
    pub atype: u8,      // 5-bit broadcast AVP type
    pub value: Vec<u8>, // 1..8 octets
}

impl Avp {
    /// Payload length of this AVP in octets (ETSI param-len, 1..8).
    pub fn len(&self) -> u8 {
        self.value.len() as u8
    }
    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }
    /// Human-readable AVP name, resolved from (param-len-type, param-len) via
    /// ETSI TS 102 744-3-1 tables 5.12-5.19. None for an unallocated pair.
    pub fn name(&self) -> Option<&'static str> {
        avp_name(self.atype, self.value.len() as u8)
    }
}

/// Resolve a Bearer Control AVP name from its 5-bit param-len-type and its
/// octet length (1..8), per ETSI TS 102 744-3-1 tables 5.12-5.19.
pub fn avp_name(plt: u8, len: u8) -> Option<&'static str> {
    let n = match (len, plt) {
        (1, 0x01) => "TimingCorrection",
        (1, 0x02) => "ReturnBearerType",
        (1, 0x03) => "SlotSizeControl",
        (1, 0x04) => "MinResWait",
        (1, 0x05) => "AllocationSize",
        (1, 0x06) => "SlotSharing",
        (1, 0x07) => "FracPeakDataVolAndLFrac",
        (1, 0x08) => "StatusAckControl",
        (1, 0x09) => "ReportControl",
        (1, 0x0A) => "MinContStatusDelay",
        (1, 0x0C) => "ForwardCarrierLoss",
        (1, 0x0D) => "RandomisingControl",
        (1, 0x0E) => "ResWaitMultiplier",
        (1, 0x0F) => "CommonSigRetry",
        (1, 0x10) => "RNCId",
        (1, 0x12) => "ForwardBearerCodeRate",
        (1, 0x13) => "ReceivedSignalQuality",
        (1, 0x14) => "SignalQualityMeasInterval",
        (1, 0x15) => "LeapSecond",
        (1, 0x16) => "InitialRandomAccessBurst",
        (1, 0x17) => "ReturnLinkReferenceLevel",
        (1, 0x18) => "TimingCorrectionUpdateInterval",
        (1, 0x19) => "MaxDelayAndDelayRange",
        (1, 0x1A) => "ReferenceLevelAcknowledge",
        (1, 0x1F) => "NASSystemInfo",
        (2, 0x00) => "ForwardQoSControl",
        (2, 0x01) => "TimingCorrection",
        (2, 0x02) => "QDiff",
        (2, 0x03) => "SubbandCFOffsets",
        (2, 0x04) => "BeamInfo",
        (2, 0x0B) => "InitialReferenceLevel",
        (2, 0x12) => "ForwardBearerCodeRate",
        (2, 0x15) => "SatelliteLocation",
        (2, 0x16) => "InitialRandomAccessBurst",
        (2, 0x17) => "ReturnLinkReferenceLevel",
        (2, 0x1B) => "TMPayloadPosition",
        (2, 0x1D) => "RandomisedInitialAccessDelay",
        (2, 0x1F) => "NASSystemInfo",
        (3, 0x01) => "ChannelNo",
        (3, 0x05) => "SubbandCFOffsetChange",
        (3, 0x0B) => "InitialReferenceLevel",
        (3, 0x10) => "ControlledRandomAccess",
        (3, 0x12) => "ForwardBearerCodeRate",
        (3, 0x15) => "AccessControl",
        (3, 0x16) => "InitialRandomAccessBurst",
        (3, 0x1E) => "PLMNInfo",
        (3, 0x1F) => "NASSystemInfo",
        (4, 0x01) => "ChannelNo",
        (4, 0x02) => "SleepMode",
        (4, 0x0B) => "InitialReferenceLevel",
        (4, 0x10) => "ControlledRandomAccess",
        (4, 0x11) => "SharedReservationAccess",
        (4, 0x12) => "ForwardBearerCodeRate",
        (4, 0x15) => "GPSPolicyInfo",
        (4, 0x16) => "InitialRandomAccessBurst",
        (4, 0x1E) => "PLMNInfo",
        (4, 0x1F) => "NASSystemInfo",
        (5, 0x03) => "PrimaryBearer",
        (5, 0x0B) => "InitialReferenceLevel",
        (5, 0x10) => "ControlledRandomAccess",
        (5, 0x11) => "SharedReservationAccess",
        (5, 0x12) => "ForwardBearerCodeRate",
        (5, 0x15) => "SatelliteStateVectors",
        (5, 0x17) => "InitialRefLevelAndMaxCodeRate",
        (5, 0x1A) => "UTCDateAndTime",
        (5, 0x1F) => "NASSystemInfo",
        (6, 0x00) => "Type0QoS",
        (6, 0x03) => "PrimaryBearer",
        (6, 0x05) => "SubbandCFOffsetChange",
        (6, 0x0B) => "InitialReferenceLevel",
        (6, 0x10) => "ControlledRandomAccess",
        (6, 0x11) => "SharedReservationAccess",
        (6, 0x12) => "ForwardBearerCodeRate",
        (6, 0x15) => "SatelliteLocation",
        (6, 0x17) => "MaxReturnCodeRate",
        (6, 0x1F) => "NASSystemInfo",
        (7, 0x03) => "PrimaryBearer",
        (7, 0x0B) => "InitialReferenceLevel",
        (7, 0x11) => "SharedReservationAccess",
        (7, 0x12) => "ForwardBearerCodeRate",
        (7, 0x1F) => "NASSystemInfo",
        (8, 0x03) => "PrimaryBearer",
        (8, 0x0B) => "InitialReferenceLevel",
        (8, 0x11) => "SharedReservationAccess",
        (8, 0x16) => "InitialReferenceLevelSet",
        (8, 0x17) => "ReturnLinkReferenceLevelSet",
        (8, 0x1F) => "NASSystemInfo",
        _ => return None,
    };
    Some(n)
}

/// Decode an AVPList SDU payload: concatenated BCtAVPs, each a tag octet
/// `type(5) << 3 | (len-1)` followed by `len` value octets. The walk must
/// consume the payload exactly, otherwise the framing is wrong.
pub fn decode_avp_list(pay: &[u8]) -> Option<Vec<Avp>> {
    let mut q = 0;
    let mut out = Vec::new();
    while q < pay.len() {
        let tag = pay[q];
        let atype = tag >> 3;
        let len = (tag & 0x07) as usize + 1;
        q += 1;
        if q + len > pay.len() {
            return None;
        }
        out.push(Avp {
            atype,
            value: pay[q..q + len].to_vec(),
        });
        q += len;
    }
    Some(out)
}

/// Decoded head of a ReturnSchedule SDU (ETSI TS 102 744-3-1 §5.4.4): the
/// return channel plus the slot-plan list. The trailing res-plan bitmap and
/// tbcn-id-list need the per-slot-plan reserved-slot counts (Figure 5.47),
/// so they are left unparsed; everything up to the slot plans is decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReturnSchedule {
    pub offset: u8,         // 0 => 0 Hz, 1 => +1.25 kHz
    pub channel_index: u16, // 0..32767
    pub res_plan_included: bool,
    pub r_bearer_type: Option<u8>, // ReturnBearerTypeShort, if included
    pub spot_beam_id: Option<u8>,
    pub slot_plans: Vec<u8>, // each 0..15, see Figure 5.47
}

impl ReturnSchedule {
    /// Return channel centre frequency in MHz (TS 102 744-3-1 §5.4.4.1.2).
    pub fn frequency_mhz(&self) -> f64 {
        self.channel_index as f64 * 0.0025 + self.offset as f64 * 0.00125 + 1611.5
    }
}

/// Decode the deterministic prefix of a ReturnSchedule SDU payload:
/// RetChannelNumber, the inclusion flags, number-of-slot-plans, the optional
/// bearer-type-and-spotid, and the slot plans themselves.
pub fn decode_return_schedule(pay: &[u8]) -> Option<ReturnSchedule> {
    let mut r = BitReader::new(pay);
    let offset = r.bits(1)? as u8;
    let channel_index = r.bits(15)? as u16;
    let bearer_incl = r.bits(1)? == 1;
    let res_plan_included = r.bits(1)? == 1;
    let n_slot_plans = r.bits(2)? as usize + 1;
    let (mut r_bearer_type, mut spot_beam_id) = (None, None);
    if bearer_incl {
        r_bearer_type = Some(r.bits(4)? as u8);
        spot_beam_id = Some(r.bits(8)? as u8);
    }
    let mut slot_plans = Vec::with_capacity(n_slot_plans);
    for _ in 0..n_slot_plans {
        slot_plans.push(r.bits(4)? as u8);
    }
    Some(ReturnSchedule {
        offset,
        channel_index,
        res_plan_included,
        r_bearer_type,
        spot_beam_id,
        slot_plans,
    })
}

/// MSB-first bit reader over a byte slice, for the bit-packed PER fields.
struct BitReader<'a> {
    d: &'a [u8],
    pos: usize, // bit position
}
impl<'a> BitReader<'a> {
    fn new(d: &'a [u8]) -> Self {
        BitReader { d, pos: 0 }
    }
    fn bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = self.pos >> 3;
            if byte >= self.d.len() {
                return None;
            }
            let bit = 7 - (self.pos & 7);
            v = (v << 1) | ((self.d[byte] >> bit) & 1) as u32;
            self.pos += 1;
        }
        Some(v)
    }
}

/// One catalogued System Information element from a SystemInfoIndex SDU: its
/// name, version (0 = "always receive"), and instance count where carried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SysInfoElement {
    pub name: &'static str,
    pub version: u8,
    pub instances: Option<u8>,
}

/// Fully decoded SystemInfoIndex SDU (ETSI TS 102 744-3-1 §5.4.13): the
/// catalogue of System Information the RNC broadcasts on this forward bearer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SysInfoIndex {
    pub parts_present: Vec<u8>, // 1-based part numbers
    pub elements: Vec<SysInfoElement>,
}

// Element names per index part (bit 0 = MSB). "" marks a reserved bit.
const SII_PART1: [&str; 8] = [
    "primary-bearer",
    "spot-beam-map",
    "gps-ephemeris",
    "plmn-info",
    "satellite-location",
    "satellite-state-vectors",
    "utc-date-and-time",
    "timing-correction-update-interval",
];
const SII_PART2: [&str; 8] = [
    "common-signalling-retry",
    "max-delay-and-delay-range",
    "randomising-control",
    "access-control",
    "initial-random-access-burst",
    "gps-policy-info",
    "nas-system-information",
    "return-bearer-type",
];
const SII_PART3: [&str; 8] = [
    "beam-info",
    "subband-cf-offsets",
    "forward-bearer-table",
    "bearer-tables",
    "randomised-initial-access-delay",
    "intermod-test-info",
    "",
    "",
];
const SII_PART4: [&str; 8] = [
    "subband-cf-offset-change",
    "initial-reference-level",
    "leap-second",
    "",
    "",
    "",
    "",
    "",
];

// Index-element encoding per name: 1 = Type1 (version+instances, 2 octets),
// 2 = Type2 (version:4|instances:4, 1 octet), 3 = Type3 (version, 1 octet),
// 0 = no index element (utc-date-and-time, satellite-state-vectors).
fn sii_elem_type(name: &str) -> u8 {
    match name {
        "primary-bearer" | "gps-ephemeris" | "bearer-tables" => 1,
        "plmn-info" | "satellite-location" | "forward-bearer-table" | "initial-reference-level" => {
            2
        }
        "satellite-state-vectors" | "utc-date-and-time" => 0,
        _ => 3,
    }
}

/// Decode a SystemInfoIndex SDU payload in full: the index-parts-present
/// bitmap, then each present part's element bitmap and its index elements.
pub fn decode_system_info_index(pay: &[u8]) -> Option<SysInfoIndex> {
    let present = *pay.first()?;
    let parts: Vec<u8> = (0..8)
        .filter(|i| present & (0x80 >> i) != 0)
        .map(|i| i + 1)
        .collect();
    let mut q = 1;
    let mut elements = Vec::new();
    for &part in &parts {
        let bm = *pay.get(q)?;
        q += 1;
        let names: &[&str; 8] = match part {
            1 => &SII_PART1,
            2 => &SII_PART2,
            3 => &SII_PART3,
            _ => &SII_PART4,
        };
        for bit in (0..8).filter(|i| bm & (0x80 >> i) != 0) {
            let name = names[bit];
            if name.is_empty() {
                continue;
            }
            let (version, instances) = match sii_elem_type(name) {
                0 => (0, None),
                1 => {
                    let v = *pay.get(q)?;
                    let i = *pay.get(q + 1)?;
                    q += 2;
                    (v, Some(i))
                }
                2 => {
                    let b = *pay.get(q)?;
                    q += 1;
                    (b >> 4, Some(b & 0x0F))
                }
                _ => {
                    let v = *pay.get(q)?;
                    q += 1;
                    (v, None)
                }
            };
            elements.push(SysInfoElement {
                name,
                version,
                instances,
            });
        }
    }
    if q == pay.len() {
        Some(SysInfoIndex {
            parts_present: parts,
            elements,
        })
    } else {
        None
    }
}

/// Convenience: decode a PDU and return its first BulletinBoard, if any.
pub fn first_bulletin(pdu: &[u8]) -> Option<Bulletin> {
    decode_pdu(pdu)?
        .into_iter()
        .find(|s| s.kind == SduType::BulletinBoard && s.long)
        .and_then(|s| decode_bulletin(&s.payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_status_ack_list() {
        // Real capture: f8e808e8 -> two acks, seq 15/0, both tbcn 0x8E8.
        let a = decode_status_ack_list(&[0xf8, 0xe8, 0x08, 0xe8]).unwrap();
        assert_eq!(
            a,
            vec![
                StatusAck {
                    seq: 15,
                    tbcn: 0x8E8
                },
                StatusAck {
                    seq: 0,
                    tbcn: 0x8E8
                },
            ]
        );
        // Odd length is rejected (framing error).
        assert!(decode_status_ack_list(&[0x01, 0x02, 0x03]).is_none());
    }

    #[test]
    fn decodes_avp_list_exact_walk() {
        // Real capture (7,0): tag 0x91 = type 18, len 2, value 203e.
        let a = decode_avp_list(&[0x91, 0x20, 0x3e]).unwrap();
        assert_eq!(
            a,
            vec![Avp {
                atype: 18,
                value: vec![0x20, 0x3e]
            }]
        );
        // Real capture (7,1) long walks to exactly 13 octets, 4 AVPs.
        let p = hex("ab733cea601000b108af21010d");
        let a = decode_avp_list(&p).unwrap();
        assert_eq!(a.len(), 4);
        assert_eq!(
            a.iter().map(|v| v.atype).collect::<Vec<_>>(),
            vec![21, 2, 22, 4]
        );
        // A truncated value makes the walk fail rather than over-read.
        assert!(decode_avp_list(&[0x91, 0x20]).is_none());
    }

    #[test]
    fn decodes_return_schedule() {
        // Real capture 1f1d0f: offset 0, channel 7965, 1 slot-plan = 15.
        let r = decode_return_schedule(&hex("1f1d0f")).unwrap();
        assert_eq!(r.offset, 0);
        assert_eq!(r.channel_index, 7965);
        assert_eq!(r.slot_plans, vec![15]);
        assert!(!r.res_plan_included && r.r_bearer_type.is_none());
        assert!((r.frequency_mhz() - 1631.4125).abs() < 1e-6);
        assert_eq!(
            decode_return_schedule(&hex("1f270f"))
                .unwrap()
                .channel_index,
            7975
        );
    }

    #[test]
    fn names_avps_from_tables() {
        // tag 0x91 = plt 18, len 2 -> ForwardBearerCodeRate (table 5.13).
        let a = decode_avp_list(&[0x91, 0x20, 0x3e]).unwrap();
        assert_eq!(a[0].name(), Some("ForwardBearerCodeRate"));
        assert_eq!(avp_name(0x10, 1), Some("RNCId"));
        assert_eq!(avp_name(0x1F, 8), Some("NASSystemInfo"));
        assert_eq!(avp_name(0x1F, 7), Some("NASSystemInfo"));
    }

    #[test]
    fn decodes_system_info_index_full() {
        // Real static capture decodes exactly (16/16 octets).
        let s = decode_system_info_index(&hex("e055e51107ff05010501060501018001")).unwrap();
        assert_eq!(s.parts_present, vec![1, 2, 3]);
        // Part one: spot-beam-map v229, plmn-info v1 i1, satellite-state-vectors
        // (no element), timing-correction-update-interval v7.
        assert_eq!(
            s.elements[0],
            SysInfoElement {
                name: "spot-beam-map",
                version: 229,
                instances: None
            }
        );
        assert_eq!(
            s.elements[1],
            SysInfoElement {
                name: "plmn-info",
                version: 1,
                instances: Some(1)
            }
        );
        assert!(
            s.elements
                .iter()
                .any(|e| e.name == "satellite-state-vectors" && e.version == 0)
        );
        assert_eq!(
            s.elements.last().unwrap(),
            &SysInfoElement {
                name: "beam-info",
                version: 1,
                instances: None
            }
        );
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn walks_a_real_broadcast_pdu() {
        // c9 2e 48 2b ... spot-beam-map(8) long, length 0x2b+1=44 octets, then CRC
        let mut pdu = vec![0xC9, 0x2e, 0x48, 0x2b];
        pdu.extend(std::iter::repeat_n(0u8, 44));
        pdu.extend_from_slice(&[0x12, 0x34]); // CRC placeholder
        let sdus = decode_pdu(&pdu).expect("walk");
        assert_eq!(sdus.len(), 1);
        assert_eq!(sdus[0].kind, SduType::SpotBeamMap);
        assert_eq!(sdus[0].payload.len(), 44);
    }
}
