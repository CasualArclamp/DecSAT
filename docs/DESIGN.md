<!-- made by CasualArclamp -->
# DecSAT — Design

A Rust **DVB-S2 / DVB-S2X** receiver with **ACM** (Adaptive Coding & Modulation), **GSE** de-encapsulation to **IP (PCAP)**, **TS** extraction, and a matching **modulator** for loopback and ACM test-signal generation. HackRF One based, with IQ-file replay.

Status date: 2026-10-08 (kickoff). This document is the source of truth for scope and milestones — read it before continuing work. Decisions here come from the kickoff Q&A with Rory.

---

## 1. Goals & non-goals

**Goals**
- Receive and decode DVB-S2 and DVB-S2X signals that fit a HackRF One (symbol rate up to ~15 MS/s; practically 125 kS–10 MS/s is the sweet spot).
- Full **ACM/VCM**: demodulate each PLFRAME at whatever MODCOD its PLHEADER declares, frame by frame, with no prior knowledge.
- De-encapsulate **GSE** → reassemble **IPv4/IPv6** → write **PCAP** + show live stream stats. Handle the proprietary GSE variants real operators use (see §6).
- Extract **TS-mode** BBFRAMEs → `.ts` (most amateur DATV is still TS).
- A **modulator** (TX) that produces spec-correct S2/S2X signals (HackRF TX or IQ file) so we can generate ACM/GSE test signals and run end-to-end loopback — real ACM/GSE captures are scarce.
- egui/glow GUI + CLI, same look/feel as DecDRM. Portable exes + GitHub releases + CI.

**Non-goals (for now)**
- Channel bonding (S2X Annex D) and wideband / time-slicing (Annex M) — need multiple tuners or >20 MHz; file-only if ever.
- Full two-way ACM link with a return channel (we build the pieces — RX SNR estimate + TX per-frame MODCOD — but not the closed loop over a radio return path now).
- Breaking conditional access. A BISS stream is descrambled only with a key you hold (see *BISS and the in-app player* below); nothing here attacks keys or CA systems.
- Formal DVB certification. "Compliant" here = matches the normative bit/symbol processing and verifies against reference vectors for everything a HackRF can receive.

**Targets:** QO-100 & amateur DATV; narrow Ku/C SCPC/VSAT IP carriers; wide broadcast muxes (file replay only — too wide for HackRF live); own HackRF TX later.

---

## 2. Signal chain (RX)

```
HackRF / IQ file
  → AGC + DC/IQ-balance
  → resample to N samples/symbol
  → matched filter (RRC, roll-off from PLHEADER search / config)
  → timing recovery (Gardner)
  → coarse+fine carrier frequency & phase recovery
  → PL sync: SOF correlation (25 symbols) + PLS code decode (64→7 bits)  → MODCOD, FECFRAME type, pilots?
  → pilot-aided phase tracking
  → PL descramble (gold code, index from config/search)
  → de-map to soft bits (LLRs) for the declared MODCOD
  → LDPC decode (DVB-S2/S2X H-matrices; normal 64800 / short 16200 / medium 32400)
  → BCH decode (outer)
  → BBFRAME  → BBHEADER parse (CRC-8) → MATYPE (TS/GS, SIS/MIS, CCM/ACM, ISSYI, NPD, RO), DFL, SYNC, UPL …
      ├─ GS (generic stream) → GSE de-encapsulation → reassembly → IP → PCAP + stats
      └─ TS (transport)      → TS reassembly (incl. CRC variants) → .ts
```

ACM/VCM is inherent: every PLFRAME carries its own MODCOD in the PLHEADER, so the demod re-selects constellation + LDPC rate per frame. VCM = fixed set over streams; ACM = time-varying; same code path.

## 3. Signal chain (TX / modulator)

Mirror of RX: input bytes (TS, or GSE-encapsulated IP, or BBFRAME) → BBHEADER + CRC-8 → BB scrambling → BCH encode → LDPC encode → bit interleave → map to constellation → PL framing (SOF + PLS + pilots) → PL scramble → RRC pulse shape → resample → HackRF TX / IQ file. Used for loopback tests and ACM test-signal sequences (script a MODCOD schedule).

---

## 3a. Application shape: wideband waterfall + VFOs

Decided 2026-10-08, at Rory's request: the app works like **SDR++**, not like a
single-carrier decoder. This shapes the engine, so it lands before the FEC work.

```
IqSource (HackRF 20 MS/s, or a wideband file)
  │
  ├─► wideband FFT ──► spectrum + scrolling waterfall (the whole span)
  │
  ├─► carrier detector ──► candidate carriers marked on the waterfall
  │
  └─► ring buffer ──┬─► VFO 1: DDC (NCO mix + decimate) ─► decoder ─► output
                    ├─► VFO 2: DDC ─► decoder ─► output
                    └─► VFO n: …                    (one worker thread each)
```

- A **VFO** is a centre frequency, a bandwidth and a chosen decoder. Drop one by
  dragging on the waterfall, or by clicking a detected carrier (which sizes it
  correctly for you). Several decode at once, one worker thread each, with a CPU
  meter per VFO and an enable/disable that does not delete it.
- **FEC decoding spreads over the machine** (2026-10-17): each DVB-S2 VFO's FEC
  thread sends a backlog of PLFRAMEs (up to two per pool thread) to one
  work-stealing pool shared by all VFOs (`decsat-engine::fec::pool`, rayon,
  two threads fewer than the machine has), then takes the decoded frames
  through GSE/TS in order. One VFO with a backlog can use every pool thread;
  several share them. The LDPC kernel has an AVX-512 copy picked at run time
  (`is_x86_feature_detected!`, ~4.5x on a Zen 5; plain x86-64 elsewhere) and
  the LLR demapper an AVX2 one, so the one portable exe is fast where it can be.
  The block FIR (`decsat_dsp::dot::fir_cr`) has AVX2 and AVX-512 copies, picked
  the same way (1.7x and 2.5x SSE2 on a Zen 5, bit-identical results). The GUI's
  status bar names the level this CPU gets.
- **Carrier detection** sweeps the band estimator (§ `decsat-engine::estimate`)
  across the span and marks each candidate with its centre and estimated symbol
  rate. The estimate is good to a few percent, which is close enough to seed a
  VFO.
- **Layout**: combined spectrum + waterfall filling the top of the window, a
  side bar listing the VFOs, and the selected VFO's decoder settings,
  constellation and statistics below it.
- **Finer when zoomed in** *(2026-11-19, asked for by Rory; from DecAero)*:
  once a pixel is narrower than one FFT bin, the window tells the engine the
  view (`Engine::set_view`) and the spectrum thread transforms a stretch of
  it `pixels / view width` seconds long, up to 1 s
  (`decsat-engine/src/zoom.rs`): a bin a pixel from the first step in, down
  to 1 Hz bins. (DecAero's square-root rule was tried first; Rory: "needs
  more resolution fully zoomed in", then "make it change res faster so it's
  higher res for the zoom level".) A view up to a tenth of the span is mixed
  to zero and decimated first (a `Ddc` over twice the view); a wider one is
  transformed at the full rate and the bins about the view kept. The wheel
  now stops at a 500 Hz view, not at 32 FFT bins. Levels are on the FFT's
  own scale, so noise and carriers keep their colours. The finer rows are
  kept beside the waterfall's rows and drawn into a second ring texture, one
  column a screen pixel, clear where there is none: zooming or panning never
  blanks the waterfall, and the detail fills in from an eighth of the
  stretch on. A row from a deeper zoom than the view now is drawn at its
  mean power a column, so it does not stand out. Stretches shorter than a
  row are averaged (up to 16); deeper ones are single transforms and smear
  in time by their own length. Measured on a 5 MS/s recording: no change in
  CPU that shows (11.0 s of CPU in 10 s at full span, 10.4 to 11.4 zoomed).
  A local engine only: a server's waterfall is drawn as sent. Unattended:
  `--view LO_HZ:HI_HZ`.
- **60 rows a second** *(2026-11-19, asked for by Rory: "check the FFT is
  working at 60 Hz"; it was 25)*: the spectrum thread makes a row every
  1/60 s of signal, counted through the blocks, so the rows are evenly
  spaced whatever the block length (`display_rows_per_sec`); the blocks the
  VFOs get stay 25 a second, so no decoder sees a change. A row reaches back
  over the block join (two FFTs of the past are kept), so a large FFT at a
  low rate overlaps its rows instead of slowing them. The FFTs averaged a
  second are held at 1200 (48 a row at 25, 20 a row at 60), so more rows
  cost no more transforms. The rows reach the window in bursts (a file's
  block; a Pluto at 6 MS/s hands over about 13 rows every 200 ms), and
  drawing a third of what waited each frame was jerky on the radio (Rory's
  film: 0 to 5 px a frame, three or four frames in twelve still). The GUI
  now paces them (`decsat-gui/src/row_pacer.rs`): rows leave a queue at the
  rate they arrive at over the last 3 s, trimmed so the queue's low point
  sits at 3 rows, and the waterfall is drawn the due fraction of a row on
  (`History::slide`), so it moves the same distance every frame. Filmed on
  a 5 MS/s recording at 60 frames a second: 1.05 px a frame, standard
  deviation 0.12 (the release before, 25 rows a second: 0.99, deviation
  0.95). The burst pattern of the film is a unit test; not filmed on the
  radio by me. The waterfall lags the signal by what is queued (about a
  burst). The automatic
  levels and the smoothed trace keep their pace in time. The waterfall's 512
  rows are now 8.5 s (20 s before). Measured on a 5 MS/s recording, 12 s
  runs: 12.9 → 12.7 s of CPU at full span, 13.0 → 12.8 at a 20 kHz view,
  12.6 → 12.7 at 2 kHz. A server's waterfall stays at the rate its client
  asks for (25): every row is sent over the link.

### Decoders a VFO can run

| Decoder | What it does | Needs |
|---|---|---|
| **Identify** ("what is this?") | Blind: measures symbol rate and roll-off, estimates constellation order, and identifies the standard. See §3b. | nothing beyond M1 |
| **DVB-S2/S2X → GSE/IP** | Full ACM demod → LDPC/BCH → GSE → IP → PCAP + stream stats | M2–M4 |
| **DVB-S2/S2X → MPEG-TS** | Same demod, TS-mode BBFRAMEs → `.ts` or UDP | M2, Appendix C |
| **Generic PSK → symbols** | Any linearly modulated carrier: blind rate, carrier lock, hard decisions to a `.bin`, one byte per symbol | done |
| **TDMA bursts** | One carrier or an MF-TDMA group: bursts found and demodulated one by one, their layout (preamble, pilots, fixed fields, idle fill) read blind, slot grid, frame and terminals; data symbols to a `.bursts` file. See §3c. | T1–T2 done |
| **IS-19 DAMA outbound** | The 102.4 kBd outbounds of a DAMA telephony network on Intelsat 19 (vendor unknown, everything measured): frame sync, pilots, descrambling, the packet stream, the call signalling (request acks, channel assignments) named; packets to a `.csv` on Record. See `decsat-modem::is19` and STATUS 2026-10-15. | done |
| **Satellite beacon** | The carrier tracked and measured (frequency, drift, C/N0) and any telemetry decoded blind: PCM/PSK/PM subcarrier, PCM/PM or suppressed-carrier BPSK/QPSK; NRZ/bi-phase; IRIG-style minor frames (known or blind sync word, counter, major-frame map, word plots) or CCSDS (RS dual basis, randomiser, K = 7, TM/AOS frames); pointing tone. See §3d. | done |
| **AMSAT PSK beacon** | QO-100's 400 bit/s beacon in AO-40's uncoded format: frames, CRC, the blocks as text, housekeeping values when sent. Also the standalone sound-card app `qo100-beacon`. See §3e. | done |
| **Inmarsat BGAN forward** | The F80T4.5X-8B bearer (16-QAM, 151.2 kBd, ETSI TS 102 744): real-time carrier/timing/frame sync, ten-level turbo FEC with a re-encode acceptance test, bearer control, IP carving, findings. A port of DecBGAN; needs the free ETSI Annex C tables. See `docs/BGAN.md`. | done (physical layer) |
| **Inmarsat BGAN narrow forward** | The F80T1Q-4B bearer (QPSK, 33.6 kBd): unique-word sync, nine-level turbo FEC, and the signalling in the bearer control PDUs. By Sinager (issue 136). Needs the same ETSI tables. See `docs/BGAN.md`. | done on synthetic signals |
| **Inmarsat Classic Aero** | *(2026-11-19, asked for by Rory.)* DecAero's receiver on a VFO: `decsat-engine/src/aero.rs` runs DecAero's channel worker (`decaero-engine::channel::run`, a git dependency pinned to a DecAero commit, so there is one copy of the code; since 2026-11-19 commit 966fe8b, which adds the post-filter on 21000 bit/s speech that Rory asked for, not yet in a DecAero release) on the VFO's baseband on a thread of its own, turns its events into log lines, plays its voice through the app's player and keeps the figures for the card. Rory's choices: one decoder that names the channel itself (P 600/1200/10500, R/T bursts, C 8400/21000), VFOs placed by hand (voice assignments are logged, not followed), and the card is the DVB card with Aero's figures in its places: the margin and the Es/N0 bar ticked where the code gives up. Measured on DecAero's recordings, played `--fast`: P 1200 348 good signal units (DecAero 342), P 600 168 (168), P 10500 2720; the 21000 bit/s call decodes with +3.6 dB margin mid-call. A VFO under 4 kHz (less than 9 kS/s of IQ) names a slow channel but never locks: the card says to widen it. The voice is played through the app's own resampler, which needed no change for 8 kHz speech: measured flat to 3 kHz, −0.5 dB at 3.4 kHz, images about 4 kHz at −71 dB or lower (a test holds it). Not done: following assignments, an aircraft list, call recordings (Record writes the log as JSON records, one a line: `decsat-engine/src/aero_record.rs`, since 2026-12-21; before, a text file). | done |
| **Inmarsat GMR-2+** | *(2026-11-23, asked for by Rory.)* The IsatPhone network's 50 kHz forward control carriers on a VFO: `decsat-engine/src/gmr2/` (`mod.rs` demodulator and session, `code.rs` the block codes, `si.rs` the System Information). The coding is measured, not specified (research notes `research_notes/gmr2/NOTES.md`): tail-biting rate-1/3 K = 9 (575/623/727), punctured, interleaved, Walsh-32 with a 4-word scrambler that cancels in word pairs, so each block is a GF(2) solve done once at start; the S-SCH carries 25 bits + the 05.003 CRC10, the broadcast block 184 bits + the 05.003 Fire code. Demodulator after the notes' Python: RRC 0.35 at 4 samples a bit, runs gated on power, carrier from the squared signal's lines at 2fc ± Rb/2 (bit-spaced squaring fails on OQPSK: the other rail is mid-transition), timing and phase by the most-on-one-axis measure in 200-bit pieces. Rory's choices: 50 kHz carriers only, card only (no GSMTAP or log file), the compact Aero-style card (mockup 1 of 5), and a constellation (rail pairs, four clusters). Measured on the channel 88 recording, `--fast`: sync 203/204, broadcast 407/410, 1 % CPU of one core live. Not done: the frames 19–25 high-margin sync's own 40-bit code (unknown), the 200 kHz full-rate carriers, the beam map's corner coding. | done |
| **Inmarsat-C (STD-C)** | *(2026-12-04 to 2026-12-05.)* The forward channels of the Inmarsat-C store-and-forward service on a VFO: the NCS common channel and the LES TDMs (1200 Bd BPSK, 8.64 s frames). Frames, packets and their checksums, the signalling in words, messages put back together per logical channel and EGC (SafetyNET/FleetNET) messages per sequence number, and every message's bytes kept whole and classified: IA5, ITA2, 8-bit text, known binary formats, or high-entropy (likely encrypted or compressed). Identify names the carriers, so `decsat scan --decode` finds and decodes them without help. See §3f. | done |
| **IQ recorder** | That VFO's narrowband IQ to a file | M1 |
| **Spectrum only** | Zoomed spectrum, level, occupied bandwidth; no decode | done |

## 3b. "What is this?" — the Identify decoder

Drag a VFO over an unknown carrier and it reports what it can. Deliberately
split into what can be known for certain and what can only be guessed, because
over-claiming here would be worse than useless.

**Measured (no standard assumed):**
- **Symbol rate.** Seeded by the equivalent-noise-bandwidth estimate (exact for
  a root-raised-cosine spectrum at any roll-off), then refined by *spectral
  self-correlation*: a linearly modulated signal with excess bandwidth
  (α > 0) has correlated spectral components exactly `Rs` apart, so
  `C(ν) = Σ_f X(f)·conj(X(f−ν))` peaks at `ν = Rs`. Finally polished by
  maximising a timing-error metric over candidate rates.
- **Roll-off**, as occupied bandwidth / Rs − 1, snapped to the legal S2/S2X set
  {0.35, 0.25, 0.20, 0.15, 0.10, 0.05}.
- **Constellation order**, from the amplitude histogram: counting rings
  separates QPSK / 8PSK / 16APSK / 32APSK without decoding anything.

**Identified with certainty:**
- **DVB-S2 / S2X.** Run [`PlHeaderCorrelator`]: a PLHEADER correlation peak
  repeating at exactly the spacing the decoded PLS code predicts is a very
  strong signature — a 90-symbol known pattern recurring on a predicted grid.
  That also yields the MODCOD, FECFRAME length, pilots, and whether the frame
  is a dummy. S2X-only features (VL-SNR header, superframing) separate S2X
  from S2.

**Reported as a guess, labelled as one:**
- Anything with no PLHEADER. QPSK with no PLHEADER peak is *consistent with*
  DVB-S, but confirming it needs Viterbi plus the 204-byte RS frame sync, which
  DecSAT does not implement; the UI will say "QPSK, no DVB-S2 PLHEADER —
  possibly DVB-S" and not pretend otherwise.
- Unrecognised signals get their measured parameters and an explicit "does not
  match DVB-S2/S2X", which is honest and still useful.
- A CW tone or an empty band is called out from the band estimate alone (very
  narrow with a high peak-to-floor, or nothing above the floor).

## 3c. TDMA bursts

Asked for 2026-10-14 ("can you make support for TDMA stuff"). Rory's
answers: a **burst analyser**, a **burst demodulator** and **payload
decoding**, in that order; targets **anything bursty** (generic blind tools
first, vendors as captures come — the kit on the live IS-19 group is not
known); a **VFO decoder with a burst panel**, one VFO able to span a whole
group.

`decsat-engine::tdma`, per VFO:

1. **Channels**: the first look's carriers (spectrum), each with its rate
   (cyclic line of the envelope), roll-off (fit to the masked spectrum) and
   centre; then a mixer, a light decimating FIR (the matched filter after it
   removes the neighbours, so it only stops aliases) and the RRC matched
   filter, at ≥ 3.2 samples a symbol.
2. **Bursts** (`burst.rs`): envelope over 6 symbols against a forgetting
   histogram — floor = its 0.3 % point (a loaded carrier shows noise only in
   its guard times), bursts' level = the median clear of it; hysteresis at
   60/40 % of the dB span, a state change held 3 symbols; edges then set per
   burst at half its own level.
3. **Demodulation** (`demod.rs`), each burst on its own: Oerder & Meyr
   timing, carrier from the M-th power (FFT, then block phases fitted with
   a line); once every burst's carrier agrees (terminals locked to the hub)
   the FFT is skipped.
4. **Layout** (`layout.rs`): bursts of the commonest length lined up on one
   (lag and phase), averaged per position; idle fill (bursts matching the
   average everywhere) set aside; |mean| > 0.6 = fixed. Runs read as
   preamble (with a varying field inside), pilots (commonest spacing and
   residue), fixed fields, postamble. Each burst is then fitted: lag and
   phase from the fixed symbols, phase tracked through them, data symbols
   out, idle flagged.
5. **Time plan** (`slots.rs`): slot from consecutive spacings (least
   squares over 1–4-slot spacings); frame from the empty-slot
   autocorrelation, made exact on the silences (longest gaps, one a frame):
   pairwise spacing / frames, median, then least squares. Slots are counted
   from each frame's start — frames need not hold whole slots.
   **Terminals**: bursts grouped by power, carrier and offset in the slot
   (the carrier tolerance scaled to the measured scatter).

6. **Terminals by field**: when the preamble holds a short varying field
   (≤ 12 symbols), each burst's value (snapped to the commonest within a
   symbol; small values a symbol from a far commoner one folded in) names
   its terminal — live, one value a terminal, each at its own power.

T3 so far (2026-10-14, the live group): a burst is preamble + a 5-symbol
field (the terminal; 10 bits with strong short parity checks — a small
block code) + a ~624-symbol main codeword + an 18-symbol fixed word + a
~123-symbol trailer that differs on every burst, idle ones too. The main
codeword shows no parity check within any 14-bit window (Walsh–Hadamard of
every window's patterns over 1900 bursts, busy XOR the fill): a long code
— turbo, LDPC or an interleaved product code. At ~5 dB Es/N0 (symbol error
rate 6.6 % against the fill) blind rank methods fail; a cleaner capture, or
the network's outbound to name the vendor, comes first. Weak carriers
(≤ 7 dB) still fragment; detecting bursts on their preamble once the layout
is known is the fix.

**Plans from the hub (added 2026-10-15/16).** A Return pool VFO
(`DecoderKind::ReturnPool`) demodulates every burst by the hub's own burst
time plan, read by another VFO on the outbound and passed between VFOs in
the engine's `plan_feed`. Two hubs so far:

- a **Newtec** hub's table D1h in MPEG-TS (`decsat_ts::newtec`,
  `tdma::pool_bursts`): Mx-DMA, a plan every 40.2 ms;
- a hub that **signals in GSE** (`decsat_gse::inroute`,
  `tdma::inroute_bursts`, 2026-10-16): non-IP PDUs 0001h (a 46.08 MHz
  clock) and 0004h (an inroute table with uplink frequencies, burst
  configurations with slot lengths in 27 MHz ticks, and a plan an inroute
  every 125 ms frame: a 12-bit terminal and 4-bit kind a slot). The pool
  puts the inroutes on its spectrum (the table's frequencies as a comb),
  its frames on the inroutes' guard silences, and the plans on the frames
  by the lead under which the plans' owners best explain the slots'
  powers; the bursts (8PSK, a 34-symbol preamble, four known symbols every
  30) go to the same `BurstDemod` as Newtec's, told their layout.

## 3d. Satellite beacons

Asked for 2026-10-15 with a recording of the Intelsat 19 beacon at
12 253.468 MHz (PCM/PSK/PM: 4800 bit/s bi-phase on a 48 kHz sine
subcarrier, index ≈ 1.2 rad, 2048-bit frames on IRIG's FAF320, a 0–31
counter). Rory's answers: **any phase-modulated telemetry beacon and CCSDS
spacecraft**; the card shows **telemetry frames, level and frequency
charts, a word plotted on click, and a pointing tone**; Record writes
**frames (.bin + .csv) and a level log**.

`decsat-engine::beacon` (carrier, pm, bits, synth) and `decsat-modem::pcm`,
`decsat-modem::ccsds`:

1. **Carrier**: strongest narrow line in a 0.8 s first look (the VFO's
   centre preferred), ≥ 20 dB over the floor in ~4 Hz bins and ≥ 5 % of the
   power; a 2nd-order PLL (50 Hz pulling in, then sized to a 20 dB loop SNR
   and to 1/60 of the subcarrier); C/N0 from the loop's coherent mean
   against the spectrum's floor (10th percentile, stopband bins under the
   upper quartile − 20 dB left out); index from J₀(m)² (or cos² m).
   No line: Identify's look and the generic PSK demod (BPSK/QPSK).
2. **Modulation** on the loop's phase φ: the subcarrier is the strongest
   line of φ²'s spectrum whose half has φ's excess power spread
   symmetrically about it (a DDC + Costas loop then takes it to baseband);
   else bi-phase data straight on φ. Bit rate: the lowest of the strong
   line family in the squared derivative's spectrum; bi-phase when, at
   twice that or at it, integrated chips pair up opposite nine times in
   ten. DTTL bit sync (integrate-and-dump), the bi-phase pairing followed.
3. **Frames** (`pcm::Framer`): known words (CCSDS ASM, IRIG 32/24/16-bit)
   by grid of hits, in the direct and the differential reading, either
   polarity (per frame: alternating sync is fine); failing those a blind
   word from the autocorrelation's period and the longest run of fixed
   bits; slips of ≤ 2 bits, a 4-frame flywheel. Counter: a byte (or its
   low bits) stepping by one, nine steps in ten.
4. **CCSDS** (`ccsds`): the codeblock after the marker — RS E = 16/8,
   I = 1…8, virtual fill, dual basis or not, randomised or not — chosen by
   which makes every codeword of a few blocks decode (else an uncoded frame
   whose CRC checks); TM/AOS primary headers, VC counts, the FECF. The
   K = 7 code: when 20 000 bits frame on nothing, eight Viterbi readings
   (CCSDS inverted G2 or plain, either output first, either pair phase)
   run until one frames on the marker. (A blind code search was fooled by
   randomised fill — the input itself obeys a short recurrence — so the
   book's code is tried instead.)
5. **Log** shared with the GUI behind a mutex: 4 h of half-second points,
   8192 frames, the major-frame map and per-cell change counts.

Identify runs `beacon::look` first: a line with a subcarrier (or ≥ 20 % of
the power and bi-phase on the phase) is named "Satellite beacon …"
(`names_beacon`), a plain line stays *narrow carrier* with its C/N0.
BPSK whose symbols pair up opposite is called bi-phase (likely one sideband
of a beacon's subcarrier), not a K = 2 code. A bracket claimed on a narrow
carrier goes to the beacon decoder in a 200 kHz VFO.

Two spacecraft formats are read further: JCSAT-17's (`beacon::nav`) and
Eutelsat 172B's (`beacon::aocs`, 2026-12-29, the layout from RobVK8FOES's
ccsds_decoding_tools). The second shows a value only when an orbit that is
one has come, and its page byte then sorts the CCSDS frames into the map's
28 rows. A 27 s recording (2026-10-15) decodes, with no burn in it, so the
check of a burn is tested on made-up frames only. The satellite sends the
Sun, the quaternions and the inclination vector in J2000 but the Earth's
angle in the frame of the date: the precession goes between, dated by the
on-board clock (zero at 2017-06-01). The sent Sun azimuth is 0.85° from the
one worked out, for a reason not known. The words of the map can be read as 8/16/32 bits, 1750A or IEEE floats
(`beacon::words`).

Not done: FM/FM (IRIG analogue subcarriers), turbo/LDPC-coded CCSDS,
space packets inside transfer frames.

## 3e. AMSAT's PSK beacon (QO-100)

Asked for 2026-11-10 with WebSDR recordings of QO-100's 10489.750 MHz
beacon. `decsat-modem::p3beacon` has the frames and `decsat-modem::p3rx` the
receiver, in that crate so the standalone app needs no codecs or engine.

BPSK, differential then Manchester, 400 bit/s; 32-bit sync 0x3915ED30; 514
bytes (512 of block, CRC-16/CCITT-FALSE), no FEC. Blocks seen on 2026-11-09:
K, L, M, N, plain ASCII in 64-character lines.

The receiver is feed-forward: carrier from the line of the squared signal
(after mixing and filtering: squared at 8 kS/s, a carrier above 2 kHz
aliases), phase from the smoothed square, bit instants from the best fit
over ±60 ms. A WebSDR's audio drops samples, and a tracking loop took seconds
to recover from each. The windows hold half-second blocks; the sign the
halved phase leaves open is settled by re-reading the last bits.

What the beacon carries today: **no voltages or temperature**. The K block,
which had them in 2019 (`UPT`, `TEMP`, `VOLTAGES`, `TFL`...; EA4GPZ's post),
was received blank with a good CRC. [`parse_telemetry`] reads that wording
should it return; which rail each voltage is has not been published.

Between the uncoded frames (25.4 s apart, not 10.4) the beacon sends the
block's first 256 bytes again in AO-40's FEC format (`decsat-modem::p3fec`),
51 bytes of filler after the frame: two RS(160,128) codewords with bytes
alternating (CCSDS's code, conventional basis), CCSDS randomiser, K = 7
rate 1/2 with the second output inverted and a 6-bit tail, laid down the
columns of a 65 × 80 block whose first column is a 65-bit sync vector
(x⁷ + x³ + 1 from all ones), sent row by row. Found by the sync vector in
the soft differential bits, checked by the Reed–Solomon code. All of that
was worked out on, and matches, blocks received 2026-11-09; the K block's
telemetry lines fall inside the 256 bytes.

Not done: AO-40's binary A blocks' calibrated channels (no table for
QO-100; a binary block shows as hex).

Mono WAV files read as a real signal (Q = 0), so a WebSDR's audio opens as
a capture.

## 3f. Inmarsat-C (STD-C)

*Planned 2026-12-04; all seven steps of *Order of work* built 2026-12-04 to 2026-12-05.* Asked for with these
requirements: decode Inmarsat-C messages, detect encrypted content,
decode ITA2 and any other encoding a message may use, and find and decode
the carriers without help (`decsat scan FILE --decode`; added the same
day).

The reason for writing our own decoder is SatDump's (`inmarsat_std_c`,
which decodes these carriers today). It turns message bytes into text in a
way that loses them, so ITA2 and binary messages come out about half
destroyed and cannot be repaired from its output (see *What SatDump gets
wrong* below).

### Scope

- **Received:** the forward (shore to ship) carriers in L band, about
  1537–1545 MHz. Two kinds have the same format: the **NCS common
  channel** (signalling, announcements and EGC broadcasts for the ocean
  region; AOR-E's at 1541.450 MHz) and the **LES TDMs** (each land earth
  station's carrier, with messages to ships; LES 112 Burum at 1539.505 MHz,
  LES 104 Telenor at 1539.595 MHz).
- **Not received:** the ship-to-shore channels. They are on the 1.6 GHz
  uplink and cannot be heard from the ground. Messages *from* ships appear
  only when an LES relays them (as e-mail replies, confirmations and so on).
- **One VFO per carrier**, placed by hand, or by `decsat scan --decode`
  on each carrier that Identify names as Inmarsat-C (see *Detection*).
  Following announcements to another carrier is not planned: the
  announcement comes at least a frame before the data, but a second VFO on
  the LES's TDM is simpler and misses nothing.

### What can be reused

| Need | In DecSAT already | To check |
|---|---|---|
| K = 7, rate ½ Viterbi | `decsat-modem::conv::Viterbi` (G1 = 171₈, G2 = 133₈, newest bit at bit 6) | Confirmed 2026-12-04: the same code. SatDump's 109 and 79 (newest bit at bit 0) are 133₈ and 171₈ with the newest bit at bit 6, sent Y first, then X. |
| 1200 Bd BPSK demodulator | `decsat-engine::psk` (generic PSK), Aero's A-BPSK receiver (600/1200 bit/s, through DecAero) | Roll-off and filtering of STD-C are not known to us. The carriers measure about 2.0 kHz wide at 1200.08 Bd, so measure the roll-off from a recording. **Found 2026-12-04:** no shaping, square pulses (see *Detection*); the decoder is its own (`decsat-engine::stdc`) on `PskDemod`. |
| A VFO decoder with a card, CLI and remote | The GMR-2+ decoder: `DecoderKind`, its view and session in `vfo.rs`, a card in the GUI, `--decoder` in the CLI, the messages in `decsat-remote` | — |

### Physical and frame layer

From SatDump's `plugins/inmarsat_support/stdc/` (GPL-3.0, as DecSAT; its
sync word is credited to Scytale-C). **Built and confirmed 2026-12-04** in
`crates/decsat-stdc` (`frame.rs`) on LES 112's carrier in the 625 kS/s
recording, demodulated by the generic PSK decoder (`--decoder psk
--modulation bpsk --symbol-rate 1200 --offset 6000 --bandwidth 3000`):

- All 9 whole frames in the 89 s decode (frame numbers 7836–7844, 10368
  symbols apart), every packet's checksum good. SatDump found 3 of them in
  the same recording, and its copy of one (7844) has a bad checksum.
- The two frames SatDump has whole are the same as ours, byte for byte.
- `tests/recording.rs` repeats this when `DECSAT_STDC_SYMBOLS` (and,
  for the comparison, `DECSAT_STDC_SATDUMP_FRM`) name the files. The
  recording stays out of the repository.

Why SatDump misses frames: the generic PSK demodulator, like SatDump's,
**slips 180° one to three times in most frames** (at Es/N0 15 dB).
SatDump tests the whole unique word at one polarity, so a frame with a
slip in it fails, or is decoded partly inverted. Here each row's
polarity comes from its own two unique-word symbols (below), and every
frame decodes. The STD-C decoder (step 2) slips as often, with a carrier
loop as narrow as 6 Hz, and the same channel error rate as the generic
one: the jumps are in the signal or the recording chain, not the loop.
They grow with the carrier's distance from the recording's centre (23 in
9 frames at +6 kHz, 49–64 at +96 to +176 kHz), which points at the
chain. Rarely a symbol is lost or gained mid-frame too (below).

The format:

- **Carrier:** BPSK, 1200 symbols/s. Measured 1200.08 Bd on AOR-E
  carriers (2026-11-11), each about +1 kHz from the 5 kHz grid (our tuning
  error).
- **Frame:** 10368 symbols = 8.64 s. 64 rows of 162 symbols. The first two
  symbols of each row are both the same bit of a 64-bit unique word.
  Found where the two symbols agree in all but 8 rows (whatever the phase;
  by chance about once in 10¹⁰). Then each row's polarity is chosen by
  dynamic programming over the rows, a change of polarity costing 3
  symbols (more than one bad row's 2, less than two rows' 4), and the
  frame is accepted with at most 12 unique-word symbols wrong and 8
  changes (searching; once following frames, 28 and 20, with the decoded
  frame's channel error rate under 15 %). The same dynamic programming
  lets each row start up to 2 symbols off, a move costing 6 symbols, for
  a symbol lost or gained mid-frame. Each row is cut out at its start and
  put right, then decoded in up to three passes, each kept only if it
  disagrees less with its own decoded bits encoded again: (1) as the
  unique word says; (2) rows moved or turned over where their 160 data
  symbols agree with pass 1's bits by 24 more; (3) inside each row, the
  run that disagrees most (Kadane, at least 10 more wrong than right)
  turned back, for a 180° jump inside a row.
- **Interleaver:** the rows are permuted, row *i* coming from input row
  (23·*i*) mod 64. Then the 64 × 160 data symbols are read column by
  column.
- **Code:** rate ½, K = 7 (see the table above). 10240 coded symbols give
  5120 bits, packed MSB first. Each frame is coded on its own **from the
  encoder's zero state and ends there** (its last 6 bits are 0: 22 frames
  of 22 on the NCS and LES 112); the Viterbi decoder is told both
  (`Viterbi::start_in`, `flush_to`). Without that, the frame number was
  the first thing lost on a weak frame. The decoded bits are encoded
  again and compared with the symbols, which gives the channel's error
  rate per frame (0 to 2.4 % on this recording before the jumps are
  found, 0.00 % after).
- **Descrambler:** each 4-byte group *i* (0–159) has its bytes
  bit-reversed, then XORed with 0xFF where a 160-entry table has a 1. The
  table is the first 160 bits of the 8-bit shift register
  x⁸ + x⁶ + x⁵ + x⁴ + 1 started from 0000 0001 (found by
  Berlekamp–Massey; a test holds it).
- **Result:** 640 bytes a frame. Bytes 2–3 of the Bulletin Board, the
  packet (0x7D) that starts every frame seen, are the frame number
  (big-endian), 10000 frames a day (a frame whose first packet is not
  one, or a number over 9999, has none: the decoder counts on from the
  frame before, and says so), so frame × 8.64 s is the time of day
  **on the satellite's clock**. Use it for times, not the PC's clock
  (SatDump uses the PC's clock, which is wrong for a recording). Checked:
  frame 7841 is 18:49:06 UTC, 51 s into a recording started at 18:48:14.

### Packet layer

- **Framing:** a 640-byte frame holds packets end to end. A 0x00 header
  byte ends the frame. The header gives the type and length:
  - Short (`0xxx xxxx`): type is bits 6–4, length is the low nibble + 1.
  - Medium (`10xx xxxx`): type is the low 6 bits, length is byte 1 + 2.
  - Long (`11xx xxxx`): type is the low 6 bits, length is bytes 1–2 + 3.

  The length counts the whole packet, including the header and the
  checksum.
- **Checksum:** the last two bytes, a Fletcher-like sum: C0 += B; C1 += C0
  over the packet, with the two checksum bytes taken as 0. The checksum is
  (C0 − C1) followed by (C1 − 2·C0). A sent checksum of 0 means "none".
- **A bad packet does not end the frame.** SatDump stops at the first bad
  checksum. We skip the packet by its length and go on, if that length
  stays inside the frame. A bad header still ends the frame: its length
  cannot be trusted.
- **Types** (SatDump's list): Acknowledgement Request 0x00, Announcement
  0x01, Logical Channel Clear 0x02 and Assignment 0x03, LES TDM Channel
  Descriptor 0x04, Network Monitor 0x05, Signalling Channel 0x06, Bulletin
  Board 0x07, Acknowledgement 0x10, Distress Alert Ack 0x11,
  Login/Logout Ack 0x12/0x13, LES Forced Clear 0x19, Enhanced Data Report
  Ack 0x1A, Distress Test Request 0x20, Area/Group/Individual Poll
  0x21–0x23, Mobile-to-Base/Mobile-to-Mobile Poll 0x24/0x25,
  Confirmation 0x28, Message Status 0x29, **Message Data 0x2A**, Network
  Update 0x2B, Request Status 0x2C, Test Result 0x2D, **EGC** single
  header 0x30 and double header 0x31/0x32, and **Multiframe** start and
  continue 0x3D/0x3E (a packet larger than a frame, put back together and
  parsed again). An unknown type is shown in hex with its length, not
  dropped.
- **Fields SatDump is known to misdecode** (from our notes of 2026-11-11):
  short Login Acknowledgements (length 9) parsed as long station lists,
  Network Update frequencies, the Confirmation non-delivery code, and
  announced frequencies 0.5 MHz high. Each of these must be checked
  against the specification or a recording, not copied.

**Built 2026-12-04** (`crates/decsat-stdc/src/packet.rs`), from SatDump's
layouts (`packets_structs.h`) checked on every packet of the recordings'
frames (the NCS and LES 112 at 78 kS/s, seven TDMs at 625 kS/s: 89
frames), then on a live capture (2026-12-05 01:33–01:45 UTC, RTL-SDR at
2.4 MS/s on 1540.5 MHz, `rtl_20261204_live_1540500000_2400000_cu8.raw`):
the NCS and nine LES TDMs (101, 102, 103, 104, 112, 121, 145, 150 and
AOR-W's LES 3), 82 frames each (LES 145, weak, 79), 2,846 packets, every
checksum good. Field offsets are SatDump's, written for each type's usual
header (one byte for the Acknowledgement Request, Clear, Network Monitor,
Signalling Channel and Bulletin Board, two for the rest); a packet in
another form has its fields moved with the header (a long header one
byte later, a short one earlier). What the bytes showed:

- **Frequencies** are channel numbers of 2.5 kHz: downlink
  1525.0 + (*n* − 6000) · 0.0025 MHz. Channel 12580 in every Login
  Acknowledgement is AOR-E's NCS on 1541.450 MHz, and the station lists
  put LES 101, 102, 103, 104, 112 and 121 on 1539.665, .615, .635, .595,
  .505 and .675 MHz, where their TDMs are received. SatDump's formula is
  0.5 MHz high (the announced-frequency fault above). The uplink is the
  same channel 101.5 MHz up (Inmarsat's duplex spacing), as SatDump has
  it; it cannot be checked from the ground.
- **Station lists** (Login Acknowledgement, Network Update): 6 bytes a
  station, the channel in bytes 4–5; SatDump reads byte 4 twice (the
  Network Update fault). A channel of FFFF is none (LES 105).
- **Login Acknowledgement:** the NCS channel is bytes 5–6 and the network
  version byte 7 (SatDump reads byte 6 for both). A short one (9 bytes)
  ends at the NCS channel: no version, no list.
- **Logical Channel Assignment:** the slot number is in the low bits of
  the a.m./p.m. byte; SatDump reads the next byte, which in the
  recordings' Assignments is the checksum.
- **Acknowledgement:** errored packet numbers from byte 10 (SatDump: 9).
- **LES names:** SatDump's table writes LES 12, 21 and 44 of AOR-W as
  `012`, `021`, `044`, which C++ reads as octal (10, 17, 36).
- **Confirmation:** byte 9 counts itself, the status byte and the
  address; the address starts at byte 11. SatDump takes its first three
  characters for a non-delivery code: live, "xx@example.test" came out as
  code "xx@", address "example.test" (the Confirmation fault above). What
  a message not delivered carries there is not yet seen.
- **Announcement:** also comes short (10 bytes, a call from the ship:
  ship, station, channel, service byte), the fields one byte earlier.
  The channels announced are where the messages came: the NCS announced
  MES 1000009's message 200009 (presentation 0) on LES 121 channel 144;
  LES 121's TDM carried it on channel 144 ("… THIS IS A TEST MSG FROM
  STATION NO.1 …"), followed by an Acknowledgement Request for the
  channel; the NCS then confirmed message 200009 delivered. LES 104's
  20-byte `45 30 10 00` message came on the channel announced with
  presentation 7.
- **Network Monitor:** the short form is SatDump's layout. A medium one
  (`85 25 10 <LES> …`, on every TDM) is another: byte 3 the TDM's own
  station, then counters. Shown in hex for now.
- **EGC:** the double-header parts carry text in both: part 1's 16 bytes
  come before part 2's for the same packet number ("GALE WARNING ON " +
  "METAREA 3 …"). The text starts where SatDump's table puts it, after an
  "address" block that is 0x68, the address (one byte for a
  NAVAREA/METAREA warning, 03 for METAREA III, Greece's; four for a
  circular area, the USCG San Juan distress relay's), and two bytes that
  change with every packet (meaning unknown). Text is IA5 with **odd
  parity** in bit 7, Message Data's too.
- **Message Data:** SatDump's layout; the Message Performance
  Verification messages are "abcdefghijklmnopqrstuvwxyz123456789…" in one
  packet of 64 bytes.
- **Acknowledgement:** checked live (errored packets from byte 10).
- **Not checked** (none seen): Message Status, single-header EGC and
  multiframe packets. Types SatDump does not read (Group and Individual
  Poll, Enhanced Data Report Acknowledgement, LES TDM Channel Descriptor)
  are logged in hex.
- **After the 0x00 that ends a frame** some frames carry bytes that are
  not zero (repeating patterns, up to 340 bytes). Nothing is read there.
- **Multiframe packets** are put back together from the pieces between
  each 0x3D/0x3E packet's 2-byte header and its checksum, the large
  packet's own header giving its length; a continuation without a start
  loses the large packet and is counted. (Since the live check below: the
  pieces come to that length less 2, its own checksum not sent, so it is
  whole there, its last 2 bytes 0, and good if all its pieces were.)

### Messages

- **Message Data (0x2A)** is put back together per **LES and logical
  channel**, in packet sequence order. Gaps in the sequence are recorded
  and shown, not glued over. A message is done when its announced packet
  count has arrived, or after a timeout counted in frames, or at the end
  of a file. Nothing is thrown away at the end of a recording (SatDump
  loses every message still pending).
- **The Announcement (0x01)** gives the presentation code, priority,
  service and packet count for a ship, LES and logical channel. It is sent
  on the NCS, so it links to a message only when both carriers are
  decoded. The decoder keeps announcements from every VFO in one table, so
  a message on an LES VFO can be matched to its announcement on the NCS
  VFO.
- **EGC** (0x30, 0x31 + 0x32) is put back together per message sequence
  number, with duplicates (EGC repeats) dropped. Single-header EGC is
  included (SatDump never assembles it). The EGC header gives the
  service, priority, area or group address and presentation.
- **Raw bytes are always kept.** The JSON record of each message has its
  bytes in hex along with any decoded text. The text is never the only
  copy.

**Built 2026-12-05** (`crates/decsat-stdc/src/message.rs`; SatDump's
`msg_parser.cpp` and `egc_parser.cpp` read for comparison). Checked on
the live capture, all eleven carriers decoded at once by `scan --decode`:

- **The Announcement says when a message is whole.** Its packet count and
  its "last count", the bytes in the last packet (64, 100 and 20 for the
  messages seen, each exactly its last packet's length; for ITA2,
  presentation 6, its 5-bit characters, as the live check below found),
  close a message
  the moment its packets are in. The packets came 5 or 6 frames after the
  Announcement; one is matched to a message whose first packet comes at
  most 30 frames later, on the same station and channel. Announcements go
  into one table for every VFO (`decsat-engine::stdc`), so the NCS's VFO
  completes the TDM's messages. Without one (an AOR-W TDM's message,
  announced on an NCS not received), a message closes after 6 frames
  without a packet, and says it does not know how many to expect.
  SatDump keys messages by channel alone (not the station), closes each
  only after 30 s, keeps duplicates twice, and never gives back the ones
  open at the end.
- **Gaps** are listed by packet number; a packet sent twice is kept once
  and counted; a bad packet is left out. A first packet unlike the one in
  hand starts a new message on the channel.
- **EGC:** parts ordered by packet, part 1 before part 2; whole when the
  packet with the continuation flag clear and every part before it are
  in, else closed after 6 frames without a packet. A whole message sent
  again is dropped (counted); one that came broken is put together again
  from its repeat.
- **End of stream:** messages still open are shown as open (the CLI's
  summary, the card) and closed and recorded when the VFO goes.
- **Text:** IA5 with bit 7 dropped (odd parity there, as on air), when 90 %
  of the bytes read so; the classifier (step 6) does the rest.
- On the capture: 14 messages, 13 whole: 11 Message Performance
  Verification tests, the "THIS IS A TEST MSG" text (reference 200009),
  LES 104's 20-byte `45 30 10 00` message (presentation 7, no text), an
  AOR-W message from Burum with no Announcement, and two EGC messages,
  the METAREA III gale warning (441 bytes) and USCG San Juan's distress
  relay (640 bytes).

### Content: what each message is

This is where the requirements are met. Each message goes through these
steps in order, and the result is reported with the evidence for it, not
as a bare label.

1. **The announced presentation code**, when an announcement was seen.
   Seen in our captures: **0** (IA5), **6** (two Store and Forward
   announcements for LES 112, which sends ITA2 messages) and **7** (data:
   every Message Performance Verification test, and the LES 104 channels).
   The names are our reading and need confirming against the
   specification. The code is a hint, not the answer.
2. **IA5 / 7-bit ASCII**, with bit 7 either zero or a parity bit. The
   parity (even or odd) is found per message and checked, and failures are
   counted. EGC text uses bit 7 for parity (notes of 2026-11-11). Unlike
   SatDump, every printable character is kept: SatDump shows `$` as a
   space (and a `$` anywhere makes it take the message for binary).
3. **ITA2** (5-bit Baudot, letters and figures shifts). Packed five bits
   to a character, **least significant bit first**, starting at bit 0 of
   byte 0. This was found on LES 112's messages that SatDump shows as
   starting "H0I " (2026-12-03). The other packings (MSB first, other
   start bits) are tried too, and the best is chosen by letter and word
   statistics. Known plaintext checks the choice: LES 112 starts each
   message with its own header (`NL BURUM LES  3-DEC-2026 18:37:53 064217`
   in its IA5 messages), and the ITA2 messages decode to the same header.
4. **8-bit text**: UTF-8 if it is valid, otherwise ISO 8859-1. Messages in
   Spanish and Turkish are on the air.
5. **Known binary formats**: the distress alert and data-report position
   formats (from the specification, when we have it); file signatures (zip,
   gzip, zlib, PDF, PNG, JPEG), decompressed or saved as files where
   possible; MIME and base64 inside text.
6. **Repeated structure**: a fixed header seen across many messages of
   one LES, kept in a table. The first entry is LES 104's `45 30 10 00`:
   always 20 bytes (the header and 16 bytes that look random), only on
   LES 104, the same logical channel every 17 frames (146.9 s) for 2–8
   times, then another channel (2026-12-03, 52 messages).
7. **High entropy → "likely encrypted or compressed"**, with a
   confidence level. Entropy alone means little on 16 bytes, so the
   evidence is combined: entropy against the expected value for random
   bytes of that length, a body length that is a multiple of 8 or 16 (the
   block size of a block cipher), no compression signature, and the same
   header with a different random-looking body each time. Encryption cannot
   be proven from the bytes, and the card says so: "high entropy, likely
   encrypted (16-byte body, fixed header, 52 seen)".

Every step has unit tests on bytes from our captures, and a test set of
messages with a known answer (text from SatDump where SatDump did not lose
anything, the hand decode of the ITA2 messages).

**Built 2026-12-05** (`crates/decsat-stdc/src/content.rs`). Each message
is classified as it closes, by its VFO's `Assembler`, and carries a
`content` in its record: the kind, high, medium or low confidence, the
evidence in words, and the text when it is text. Its line ends with the
label ("ITA2 text", "IA5 text, odd parity", "high entropy, likely
encrypted or compressed (16-byte body, fixed header 45 30 10 00)"). The
order: a file signature (gzip and zlib only when they inflate; what they
inflate to classified in turn), IA5, UTF-8, ISO 8859-1, ITA2, then a
fixed header and the entropy test. What was found:

- **ITA2 bit order, settled.** On SatDump's copy of an LES 112 "H0I"
  message (bytes from 0x80 lost), only least significant bit first, each
  character's bit 1 first, from bit 0 reads: "\r\nNL T R@B LES@ …
  HERNEWS" — "NL BURUM LES", "WEATHERNEWS" with the lost bytes punched
  out. The other three orders give nothing.
- **LES 21 sends ITA2 too.** The 46 bytes on LES 21 (AOR-W) in the
  78 kS/s recording of 2026-11-13, taken until now for random, read
  "ASG 21 LES 10.10.107.21 13-NOV-2026 15:58:53 000000AAAAAA: MAIL": the
  header LES 121 puts in IA5 ("ASG 21 LES … 5-DEC-2026 …"), found by the
  header test as known plaintext. A message of 46 bytes, mostly a header
  and numbers, does not pass the word test alone.
- **The ITA2 test.** All 40 packings (bit order in the byte and in the
  character, start bit 0–4, unshift on space or not) are decoded and
  the one that reads most like text kept; it is ITA2 when it has six
  words or more, four of them in a short list of common English and
  report words and a quarter at least, a mean letter log-likelihood
  (English against uniform) of 0.2 or more, and 8–35 % spaces, or an
  LES header with a date. Calibrated on 3000 random messages at each of
  seven lengths from 20 to 250 bytes: with the share of known words
  alone one or two in 3000 of the short ones passed; with four known
  words, none.
- **IA5 parity per message.** The MPV tests are 7-bit; EGC and LES text
  odd parity. A byte with the other parity is counted, not dropped
  (3 % allowed); every printable character is kept, `$` and the last
  one included.
- **Likely encrypted.** Entropy against what random bytes of the same
  length give (3.8 bits for 16 bytes, not 8), at 95 % or more, after a
  header seen three times from one LES or known (`KNOWN_HEADERS` in `content.rs`:
  LES 104's `45 30 10 00`). LES 104's message reads "high entropy,
  likely encrypted or compressed (16-byte body, fixed header 45 30 10
  00)", high confidence, with "a multiple of 16 bytes (a block cipher's
  block)" among its evidence. Never more than "likely".
- **Base64 inside text** (three lines or more) is decoded and classified,
  as evidence of the text it is in.
- **Not done:** the distress alert and position report formats (no
  specification yet); the presentation codes are reported as evidence
  only.

### What SatDump gets wrong (and we must not)

From reading its source (2026-12-04), so that each has a test here:

- Bytes ≥ 0x80 in the binary path become spaces; in the IA5 path `$`
  becomes a space. About half of every binary or ITA2 message is lost in
  its JSON.
- Messages are judged binary by searching for certain control characters
  or `$`. The announced presentation code is never used.
- (Not a loss, corrected 2026-12-05: `message_to_string` erases the last
  character of every non-EGC message, but `PacketMessageData` sizes its
  data one byte longer than it copies, so what is erased is that zero.
  Four messages decoded by both were byte-identical.)
- Pending messages are lost at the end of a stream, and EGC messages that
  end without a closing packet are released only at the end.
- One bad checksum ends the frame.
- The sync search goes on symbol by symbol after a match, so one frame can
  be found at neighbouring positions.
- Times come from the PC's clock.
- On our 89 s recording of 2026-11-11, SatDump decoded only 3 of about 10
  frames of LES 112 and none of four other carriers, although those
  frames were nearly perfect (126–128 of 128 sync symbols). Decoding every
  frame of those recordings is the first test of our demodulator.

### Output

- **Card:** the compact Aero/GMR-2+ style. It shows the carrier (NCS or
  LES TDM, the LES's name from its Bulletin Board), Es/N0 and margin,
  frames found and decoded, packets with good and bad checksums, messages
  and EGC, and the newest lines of the log.
- **Log:** one line a packet, in words.
- **Record:** one JSON record per packet and per message (the raw bytes in
  hex, the decoded fields, the classification with its evidence). A
  SatDump-like layout (a folder per packet type) is not planned: one JSON
  Lines file per VFO is easier to search with `jq`. **Packets done
  2026-12-04:** on Record (in the CLI, `decode … --out DIR`, which needs
  no flag of its own) the VFO writes `…_stdc_{time}.jsonl` beside its
  `.frm`. Each line holds the frame's number and time of day, the
  packet's offset, type and name, header form, checksum (good, unsent or
  bad), the bytes in hex, the fields (stations with number, region and
  name; channels with their MHz; service flags by name) and the line in
  words.
- **CLI:** `decsat decode FILE --decoder stdc --offset HZ --bandwidth 5000`.

### Detection (Identify and `decsat scan`)

Required: `decsat scan FILE --decode` finds every Inmarsat-C carrier in a
capture, names it, runs the decoder on it and reports what each one
carried. `--only stdc --out DIR` keeps the JSON of each carrier. The
Identify VFO in the GUI names the carriers the same way.

**What happens today** (`decsat scan` from `main`, 2026-12-04):

- On the 625 kS/s recording, the carrier list finds all seven LES TDMs at
  about 20 dB. Identify measures LES 112 (+6 kHz) right, 1.2 kS/s, and
  sees its frame ("repeats every 156 symbols"). It measures the other six
  (+96 to +176 kHz) at **3.6 kS/s**, three times the true rate, and names
  a bogus "convolutional code K = 2". Their "repeats every 486–488
  symbols" is 3 × 162: the frame's rows, seen at the wrong rate.
- On the 78 kS/s LES 112 recording, the one carrier is **split in two**
  (−0.3 and +0.4 kHz), and each half is called "too narrow" at 1.7 and
  2.0 kS/s.
- Each TDM's sidelobes, about ±1.9 kHz away and 7 dB up, are listed as
  carriers of their own.
- `decoders_for` (`apps/decsat-cli`) maps no Inmarsat carrier but BGAN to
  a decoder. Aero and GMR-2+ are not found without help either.
  (Aero is since 2026-12-21: see `docs/STATUS.md`.)

**What is needed:**

1. **The symbol rate of narrow carriers.** Identify must measure 1200 Bd
   on every TDM, and the carrier list must give one carrier, as wide as
   the signal, for each. The cause of the 3× error and of the split is not
   known yet. It is found first, because the test below needs the right
   rate. Every narrow carrier gains from the fix, not only Inmarsat-C.
2. **The Inmarsat-C test, step 7c of Identify**, after BGAN's 7b and made
   the same way: the decoder's own acquisition test, so what Identify
   finds the decoder locks to. Run on BPSK within 2 % of 1200 Bd. It looks
   for rows of 162 symbols whose first two symbols are equal, and matches
   their sequence against a stretch of the 64-bit unique word (either
   sign, for the phase ambiguity). About 20 rows (2.7 s) is evidence
   enough: 20 unique-word bits, each sent twice, is 40 symbols, matched by
   chance once in 10¹² at one alignment, or about once in 10⁸ over all
   the alignments tried (162 offsets × 64 unique-word positions × 2
   signs). Identify already listens to more than a frame (8.64 s) at this
   rate. The hint says "Inmarsat-C (STD-C) TDM, the STD-C decoder reads
   it". Whether it is the NCS or an LES TDM is shown only once the
   decoder has read a Bulletin Board.
3. **The CLI:** `names_stdc()` beside `names_bgan()`, `decoders_for` maps
   it to `DecoderKind::Stdc`, `stdc` is accepted by `--only`, and the
   scan's report gives each carrier's frames, packets, messages and EGC,
   and the LES's name.
4. **The sidelobe carriers** stay in the list (no decoder is run on them),
   unless the fix to the carrier list removes them. This is a matter of a
   tidy list, not of a missed carrier, and comes after the rest.

**Done when:** `decsat scan --decode` on the 625 kS/s recording names
every LES TDM in it as Inmarsat-C and decodes frames on each, and on the
78 kS/s recordings names LES 112 and the NCS, with no other carrier named
Inmarsat-C. A synthetic STD-C carrier (from our own encoder, like BGAN's
`bgan_signal` test) holds the test in CI, with a BPSK carrier at 1200 Bd
that has no unique word as the case it must not name.

**Done (2026-12-04).** `decsat scan --decode`, three runs on the 625 kS/s
recording: all 13 TDMs named (not seven: six more at about 7 dB, Es/N0
5 dB, sit between them), 9 frames each, none missed. The 78 kS/s
recordings: the NCS, 13 frames; LES 112 and a second TDM 20.2 kHz above
it (Es/N0 6.6 dB, which the criterion above did not know of), 13 frames
each. Nothing else is named. What was found:

- **The pulses are square.** The forward TDMs are unshaped BPSK: a sinc²
  spectrum (nulls at ±1200 Hz, sidelobes 13 and 18 dB down at ±1.8 and
  ±3 kHz) and, once a VFO band-limits them, a comb of lines in |x|² at
  1200, 2400, 3600 Hz…, the third often the strongest. The cyclic
  estimate took the strongest line, hence 3.6 kS/s. `comb_fundamental`
  (after the cyclic refine) takes the lowest fundamental with a strong
  comb, checked against 2/3, half and three times the rate; failing one,
  a weak carrier's comb with the timing loop's error level. Over 2 s a
  5 dB TDM can still read 3.6; the longer listen gets 1.2.
- **The split** was gqrx's DC removal: a notch 11 dB deep, ±40 Hz, in the
  TDM tuned onto DC. `detect_carriers` fills such a notch first.
- **The sidelobes** are folded into their carrier, in three passes (the
  first, second and third, each 3 dB further down), so the list has one
  carrier per TDM. (Since 2026-12-05 only for carriers of 10 kS/s or
  slower, and within 4 of their symbol rates: a weaker carrier beside a
  transponder had been folded in.) A slow carrier's VFO is at least 3.5 rates wide (no
  more than 3 kHz over its listed width), for the sidelobes and comb.
- **Step 7c** (`decsat_stdc::find_rows`) compares each row's unique-word
  bit with the row before's — no sign to guess, and a 180° slip costs one
  row — at every offset where 70 % of rows have their first two symbols
  equal (columns of fill are equal too, so not only the most equal), over
  windows of up to 32 rows, a frame's length at a time (a symbol slipped
  in a fade moves the offset). It needs 24 rows, 3/4 of the changes
  right: in 13 rows random data passed at the most-equal offsets, where
  a third of the changes come right by chance. 9000 random stretches of
  3–20 s: none named. A stretch where 70 % or more of the pairs at the
  best offset are equal is turned down (2026-12-05): a carrier at 600 Bd
  or slower timed at 1200 Bd has every pair equal, and 2–5 of the Aero
  P channels at 1545.3 MHz had been named TDMs (Inmarsat-C's own: about
  a half). So the 2 s first look never names a TDM; the longer
  listen does (a TDM named is then taken as sure, not provisional).
- `scan` takes five carrier lists 500 ms apart and keeps carriers seen in
  two, merged when they drew together, and waits 8 s for the longer
  listen before it takes a provisional answer (8.5 s of signal since
  2026-12-05: see *A click in the GUI* below). A second STD-C name within
  1.5 kHz of one is not decoded twice. The report gives frames for now;
  packets, messages and the LES's name come with steps 4 and 5.

**Frames at a stream's ends, 2026-12-05.** On a 10-minute cut of a live
capture, SatDump decoded the frame the cut started inside (on 6 carriers
of 15) and the one it ended inside (82 % of it there, every packet's
checksum good), which DecSAT had not. The deframer now keeps up to a
frame of symbols from before its first frame and decodes that frame, and
at the end (`Deframer::finish`, from the session's `Drop`) the frame the
stream ended inside, the missing symbols as erasures (0). A 0 symbol
counts in neither the unique word's fit nor the channel errors, and the
error rate is of the symbols received. Such a frame is kept only if at
least 60 % of it came, it decodes under `MAX_TRACK_BER`, and its frame
number is one before the first frame's (or one after the last's): with
many erasures, a wrong decoding can fit what came. On the cut: the first
frame on all 15 carriers, the last on the 4 whose frames end there, every
packet good; SatDump had bad packets in 3 of those 4.

**A 90-minute live check, 2026-12-05** (AOR-E at 2.4 MS/s, 18:43–20:13
UTC: the NCS and 14 LES TDMs, 8 of them AOR-E stations, 6 AOR-W ones,
weaker and fading for minutes at a time; DecSAT against SatDump on every
carrier):

- **Multiframe packets lost.** A packet larger than the rest of a frame
  is sent in pieces (0x3D, then 0x3E), and the pieces come to its length
  less 2: its own checksum is not sent. We waited for those 2 bytes, and
  the next start threw the packet away, so every EGC packet that crossed
  a frame was lost: 14 of 26 EGC messages came out with packets missing
  (one broadcast split in two by the gap; the longest, every other
  packet), and a binary message of 70 packets as 61, every 7th missing. The packet is
  now whole at its length less 2, the 2 bytes 0, good if all its pieces
  were (SatDump's rule). All 25 broadcasts then whole, 24 byte-identical
  to SatDump's (the 25th SatDump had only as a later repeat).
- **ITA2 last count.** An Announcement's last count, for presentation 6
  (ITA2), counts the last packet's 5-bit characters, ⌊bytes × 8 / 5⌋, not
  its bytes (18 of 18 ITA2 messages): the "last packet 21 bytes,
  announced 33" notes were wrong. Presentation 6 is ITA2 in the evidence.
- **Damage taken for data in fades.** A frame number from a Bulletin
  Board whose checksum failed (frames "6506" and "8619" among 8344–8420)
  is not used; a Bulletin Board with no checksum (bytes 0) does not name
  the station (one named an LES TDM "reserved 0"); and a packet with no
  checksum counts only after good packets in its frame, otherwise as bad
  (15 of 15 not so were junk: 14 after a bad packet, 1 a damaged Bulletin
  Board; the 5 real ones on the NCS each after good packets).
- **What held.** The NCS and the 8 AOR-E TDMs: 625 frames of 625 each,
  every packet good; 166 of 174 Announcements matched by a whole message,
  the 8 others repeats to ships that never got one (nothing sent on the
  channel). On the AOR-W TDMs DecSAT read 550–556 frames clean where
  SatDump read 277–362; SatDump read no clean frame DecSAT did not. Frames
  clean in both were identical up to the end of their packets.
- **Left as designed.** EGC repeats (the same message sequence number)
  are dropped once one has come whole and counted (`egc_repeats`);
  SatDump writes each.

**The scan's carrier list, 2026-12-05** (a 1.8 MS/s recording of 14 LES
TDMs; the 2.4 MS/s capture again):

- **LES 101 missed.** The list's finer look (110 Hz bins) is noisy, and a
  dip in a TDM's middle was sometimes taken for its top: 16–21 kS/s for
  a 4 kHz carrier. The Identify VFO sized from that was wider than the
  12 kHz the unique-word test takes, and over its neighbours: "more than
  one carrier". A listed rate is now held to the occupied width when it
  reads over 1.5 times it (`carriers::enbw_bins`, as `estimate_band`).
- **Carriers missed by where the list was taken.** `scan` reads a file
  as fast as it goes and took its five lists in its first 2 s of wall
  time, wherever the reading was. On the 2.4 MS/s capture that missed
  four weak TDMs on the air throughout (LES 21, 1, 2 and 4, about 10 dB,
  in 5–13 of 24 lists) and listed LES 105, on for 185–345 s of 720 s, in
  1 scan of 3. The list is now taken every 0.5 s until the whole capture
  has been read (at most 60 s; 11.5 s there), a carrier kept if in two
  lists and one in eight. Identify listens from wherever the reading is,
  so a carrier in under three quarters of the lists whose answer names
  nothing and came from where it was not seen is heard again on the
  capture opened at the middle of where it was. 16 carriers named in 3
  of 3 scans (was 11), 20 messages (was 14); the 1.8 MS/s, 625 and
  78 kS/s recordings as before.

**A click in the GUI, 2026-12-05.** A click on a TDM's bracket started
the Comtech decoder. The click's auto-pick and the survey took a
provisional answer after 6.5 s of signal, but the second look ends 8 s
in (a first look of up to 2 s, then `STDC_LISTEN_S`), so every TDM was
the first look's plain BPSK/QPSK ("convolutional code K = 2"), which
`pick` gives to the Comtech type-found model. `scan`, the survey and the
click now share `decsat_engine::PROVISIONAL_LISTEN_S` (8.5 s); the GUI's
wall-time fallback is 15 s and the survey's Identify limit 20 s. Every
TDM of the 1.8 and 2.4 MS/s captures is then named on a click.

**Other paths checked against `main`, 2026-12-05** (a review for anything
the work could make worse elsewhere):

- `DecoderKind::Stdc` is the last variant, so the others keep their
  postcard indices on the remote wire; `PROTO` is 5.
- A beacon keeps no symbol rate; the beacon's second look is its own flag
  (`stdc_look_again`, not on the wire), and runs only in a VFO of 12 kHz
  or less.
- The recorder's DC notch is filled only in the receiver's own band
  (`detect_receiver_carriers`); VFO and TDMA spectra are as before.
- Identify's comb search runs only on carriers of 12 kS/s or slower.
- `scan` takes a provisional answer within 0.8 of `--timeout`, reports the
  latest one at the timeout rather than nothing, and takes the capture's
  length from the reader (a WAV header left out, one-channel files right).
- The network and SDR++ sources wait 1.5 times the sender's longest recent
  gap (0.25–1 s) for its next burst before giving the engine silence,
  instead of always 1 s.

### Where the code goes (as built)

- `crates/decsat-stdc`, a new crate like `decsat-bgan`: the frame layer
  (deinterleave, Viterbi through `decsat-modem::conv`, descramble), packets,
  messages, EGC and the content classifier. No engine or DSP dependency, so
  it can be tested on bytes and symbols alone.
- `crates/decsat-engine/src/stdc.rs`: the demodulator (resample to a few
  samples a symbol, RRC, carrier from the squared signal, timing, soft
  symbols), the unique-word search and the session that feeds the crate.
- `decsat_stdc::find_rows`, called from `decsat-engine::identify` as
  step 7c; `names_stdc` and the `decoders_for` entry in `decsat-cli`.
- The GUI card, CLI flag and remote messages as for GMR-2+.

### Test data

- GQRX recordings in cf32: `gqrx_20261111_184814_1539500000_625000_fc.raw`
  (13 LES TDMs, seven strong, 89 s), `gqrx_20261113_160852_1539505800_78125_fc.raw`
  (LES 112) and `gqrx_20261113_160032_1541450000_78125_fc.raw` (the NCS).
  They are kept outside the repository.
- SatDump's JSON from the same carriers, as a check for the packet layer:
  every packet SatDump decodes, we must decode with the same fields
  (except where SatDump is known wrong, above).

### Order of work

1. Frame layer on symbols: sync, deinterleave, Viterbi, descramble, frame
   number. Done when the frames SatDump decodes from the LES 112 recording
   come out the same here, and the code and scrambler questions above are
   answered. **Done 2026-12-04** (`crates/decsat-stdc`; see *Physical and
   frame layer*).
2. Demodulator and the VFO decoder: done when every frame of the
   recordings above decodes, and the 1541.450 MHz NCS decodes live.
   **Done 2026-12-04.** `--decoder stdc`
   (`crates/decsat-engine/src/stdc.rs`): the carrier from the squared
   signal's spectrum over 2 s, then a BPSK demodulator (carrier loop
   B·T 0.005) and the deframer; acquired again after 4 frames' time with
   none. Record writes the frames, 640 bytes each, as SatDump's `.frm`.
   Results (`decode --fast`, VFO 4 kHz):
   - 625 kS/s recording, 2026-11-11: all seven LES TDMs (+6 to +176 kHz),
     9 frames of 9 each, every packet's checksum good (244 packets).
   - 78 kS/s, 2026-11-13: the NCS (1541.450 MHz) 12 of 13 frames whole,
     LES 112 12 of 13. The two lost frames had 8–9 % channel errors, past
     what the code corrects (6.9 % still came out whole). Weak frames
     fall about 47 s and 90–100 s into both recordings, made 8 minutes
     apart on different carriers: the receiver or the recording, to look
     at.
   - Synthetic carrier, 730 Hz off, Es/N0 10 dB: every frame after the
     first.
   - **Live**, RTL-SDR V3 with an L-band patch and preamp (bias tee),
     through `rtl_tcp -T -s 1024000 -g 40` and `--net`: the NCS
     1541.450 MHz, 14 frames of 14 in 130 s, and LES 112, 11 of 11 in
     100 s; every packet's checksum good, no phase jumps, no symbol lost.
     (So the jumps in the gqrx recordings came from that chain.) The
     dongle was 0.6 kHz low, and drifted about 1 Hz/s as it warmed.
   - The live test found a fault in the network source (and the SDR++
     one, built the same way): when 100 ms passed with no data it handed
     the engine 256 samples of silence, which rtl_tcp's bursts (256 KB,
     128 ms apart at 1.024 MS/s) set off between nearly every pair, moving
     the symbol timing several times a second. Not a frame was found.
     Now silence comes only before the first data or after a second with
     none (`STALL`), with a test. (Since held to what the sender's gaps
     need, 0.25–1 s: see *Other paths checked against `main`*.)
   `crates/decsat-stdc/examples/stdc_symbols.rs` shows a symbol file's
   frames row by row (shift, polarity, errors).
3. Detection: the narrow-carrier rate fix, Identify's step 7c and
   `decsat scan --decode`. **Done** (see *Detection*).
4. Packets, signalling in words, the card and Record. **Done
   2026-12-04** (see *Packet layer* and *Output*). On the recordings:
   every packet of every whole frame reads (365 with good checksums);
   the only bad ones are in the two frames decoded at 8–9 % channel
   errors. Live (12 minutes, the NCS and nine TDMs), 2,846 packets, all
   good, the messages announced on the NCS found on the TDMs. EGC and
   Message Data lines give the start of their text. The log has a line a packet in words, the Bulletin Board and
   Signalling Channels only when they change. The card names the station
   from its Bulletin Board (the 625 kS/s recording's weak TDM at
   +186 kHz is LES 3, KDDI, of AOR-W).
5. Messages and EGC. **Done 2026-12-05** (see *Messages*). On the way,
   detection on a live RTL-SDR capture at 2.4 MS/s failed: `scan`
   takes a provisional answer after 8 s of its own time, which at that
   rate came before Identify's long listen (two DVB-S2 frames, ~61 s at
   1200 Bd), so every TDM was judged on its 1.6 s first look, too short
   for the unique word. A 1200 Bd carrier not named at first is now
   looked at again after 6 s (`STDC_LISTEN_S`), and `scan` (and the
   GUI's survey) wait for a provisional answer in signal heard
   (`VfoStatus::listened_s`), not wall time: with 17 VFOs, 8 s of wall
   time once gave each under 2 s of signal. **Detection fixed
   2026-12-05:** six scans of the 12-minute capture, all eleven STD-C
   carriers named every time, nothing else named; the 625 and 78 kS/s
   recordings as in step 3. Windows of 8.5 s, every 5 s over 100 s, on
   LES 112, LES 145, LES 104 and the NCS: 21 of 21 each (LES 112 had
   been 13, LES 145 5). What had gone wrong, each seen live:
   - **A harmonic for the rate.** The square pulses' comb put a 2 s
     look's rate at 2400 or 3600 Bd, and other narrow carriers' at 3.3–
     3.7× 1200 Bd. In a VFO up to 12 kHz wide the unique word is now
     looked for at 1200 Bd whatever rate was read (timed again from the
     baseband once there are 4.2 s of signal), and the 6 s look is asked
     for too. A chance match stays under 1e-3.
   - **A lock half the rate off.** BPSK locked 600 Hz off still looks
     locked, every other symbol turned over, so the unique word's equal
     pairs read unequal (LES 112: a CW line beside it pulled the coarse
     estimate to +292 Hz where it was −295, 8 looks of 21). Missed, it
     is locked again half a cycle a symbol either side.
   - **A line beside the TDM.** LES 145 (and LES 112) have a narrow line
     a few hundred Hz to one side holding a third of the VFO's power: it
     read as a beacon with "telemetry" at 60 or 1200 bit/s, as more than
     one carrier, or pulled the lock onto itself. A beacon verdict from a
     short look now gets the 6 s look, and a beacon or "more than one
     carrier" in a narrow VFO has the unique word looked for first: at
     1200 Bd at the VFO's centre and the band's, the lock seeded from the
     squared spectrum (unseeded, the TDM 200 Hz off was past its
     pull-in), then with the line taken out (its amplitude averaged over
     20 ms and subtracted).
   - **DVB-S2 from TDM data.** One 6 s look at LES 104 "confirmed"
     DVB-S2 32APSK 4/5 at 1.2 kS/s. At 1200 Bd the unique word is looked
     for even then (with a plain BPSK lock, not one steered by the
     headers) and outranks it, and a DVB-S2 verdict at 1200 Bd from a
     look shorter than 6 s gets the 6 s look.
6. The content classifier, with its test set. **Done 2026-12-05** (see
   *Content*).
7. Manual page (`docs/manual/inmarsat.md`, including `decsat scan`),
   features table, STATUS. **Done 2026-12-05.**

### Open questions

- The specification. Inmarsat's SDM for Inmarsat-C is not public. Field
  meanings come from SatDump and Scytale-C, and are checked on recordings.
  The presentation code names (0, 6, 7) and the binary position formats
  need a source.
- What LES 104's `45 30 10 00` messages are.

### Legal note

The LES TDMs carry private traffic to individual ships. EGC broadcasts
(SafetyNET) are public, but many countries forbid using or disclosing the
contents of private radio communications (47 U.S.C. §605 in the US,
the UK Wireless Telegraphy Act 2006). The manual page
(`docs/manual/inmarsat.md`, *Legal note*) says so.

## 4. Workspace layout

Cargo workspace `decsat`, modelled on DecDRM.

```
crates/
  decsat-core     shared types: MODCOD tables, FECFRAME params, roll-offs,
                  BBHEADER/MATYPE, config, error types, SNR/metrics structs
  decsat-dsp      AGC, DC/IQ correction, resampler, RRC filter, Gardner TED,
                  carrier recovery (coarse FFT + fine PLL), interpolators
  decsat-fec      LDPC decoder+encoder (all rates, 3 frame lengths), BCH,
                  bit (de)interleaver, (de)mapper + LLR for QPSK..256APSK, pi/2-BPSK
  decsat-frame    PLHEADER (SOF + PLS 64-bit), MODCOD/type decode, dummy frames,
                  pilot insertion/removal, PL (de)scrambler, VL-SNR header,
                  superframe (Annex E), BBFRAME assembly, BBHEADER + CRC-8
  decsat-gse      GSE de-encapsulation + reassembly; standard + proprietary
                  variants (header-len, split frag-id); label/protocol handling
  decsat-ts       TS-mode BBFRAME → MPEG-TS; null-packet reinsertion, sync,
                  Generic/Newtec CRC variants; PSI/SI analyser; outputs;
                  DVB-CSA + BISS descrambling (csa, biss); AV1 in a TS
                  (av1: AOM's mapping, both ways)
  decsat-video    the in-app TV player: ffmpeg as a child process (TS in,
                  Matroska of raw RGBA + float PCM out), the pictures timed
                  by the sound
  decsat-ip       IPv4/IPv6 parse, PCAP writer and reader, stream
                  classification + stats, blind IP-header-checksum fallback
                  search; a radar station's monitoring multicast (rcms)
  decsat-audio    multicast radio in the app: RTP/RFC 2250/3016/3640/7587
                  and raw ES depacketising, MPEG audio (Symphonia), AAC
                  with SBR/PS (libxaac), Opus (libopus), resampling, sound output
                  (cpal), recording as broadcast
  decsat-opus-sys libopus (BSD), the third_party/opus submodule (v1.6.1),
                  built with CMake; FFI bindings (from DecDRM)
  decsat-xaac-sys libxaac's AAC decoder (Apache-2.0), the third_party/libxaac
                  submodule (v0.1.13), built with cc; FFI bindings
  decsat-modem    PCM telemetry frames (IRIG-style, sync words known or
                  blind, the minor-frame counter) and CCSDS TM coding
                  (marker, randomiser, RS dual basis, transfer frames);
                  other satellite modem formats: DVB-S (Viterbi K = 7 with
                  puncturing, RS(204,188), Forney interleaving, energy dispersal),
                  generic RS over GF(256); turbo product codes, IESS-315
                  tpc_2964 (structure found blind) and Comtech TPC 7/8
                  (16K block, measured); Comtech's 8QAM rate-0.8
                  frame (UW sync and data, parity not decoded:
                  cdm8qam); modem payloads (HDLC,
                  MPEG-TS, descramblers found blind); E1/D&I++ timeslots,
                  G.711, and G.728 LD-CELP (decoder from the Recommendation,
                  plus the robbed-sync-bit framing that finds it in a
                  timeslot's sub-rate bits)
  decsat-stdc     Inmarsat-C (STD-C) forward channels, §3f: frame sync with
                  row-by-row polarity, deinterleaving, Viterbi (through
                  decsat-modem's), descrambling (frame); packets and their
                  fields (packet); messages and EGC put back together
                  (message); what a message's bytes are (content); the
                  unique-word test Identify uses (find_rows)
  decsat-io       HackRF source (libhackrf FFI / soapy), IQ file reader/writer
                  (cs8/cs16/cf32), HackRF TX sink, ring buffers
  decsat-engine   orchestrates RX (and TX) chain; ACM state; multistream/ISI
                  filter; gold-code handling; metrics aggregation
  decsat-tx       the transmitter app's engine: ffmpeg encoding a camera or
                  file live (encode, feeder), QO-100 presets (qo100), the TS
                  ring, the modulator as a sample pump, the arm gate and the
                  sinks (HackRF / IQ file / null), TxSession
apps/
  decsat-server   headless remote server (crates/decsat-remote; docs/REMOTE.md)
  decsat-cli      headless decode / modulate
  decsat-gui      egui/glow: constellation, spectrum, ACM timeline, stream table
  decsat-tx       (package decsat-tx-app) the transmitter's own window
docs/ DESIGN.md, reference/ (git-ignored), samples/ (git-ignored), exe/, scripts/, .github/
```

### BISS and the in-app player (decided 2026-10-15)

- **BISS mode 1 only**: a 12-digit key (checksums added) or 16 digits as
  typed; one control word for even and odd. BISS-E (injected ID +
  encrypted session word) is not done; its decrypted 16-digit key works.
- **Descrambled in the TS stage, ahead of everything**: analyser, MPE,
  `.ts`, UDP, HTTP and the player all see the clear stream. The key's fit
  is judged from PES start codes after descrambling.
- **Keys remembered per satellite and carrier** (`biss.<sat>.rf<kHz>khz`
  in prefs, ±300 kHz), saved once a key is seen to fit, offered once per
  VFO per carrier when it is scrambled with no key typed.
- **Player = ffmpeg.exe as a child process**, not libav linked in: no
  build or CI change, and it decodes everything contribution feeds carry
  (interlaced and 4:2:2 H.264, MPEG-2, HEVC, AC-3, S302M). The GUI hands
  the programme's PIDs to its stdin through a tap in the VFO's settings
  (`decsat_ts::TsTap`, bounded, never blocks the FEC thread); ffmpeg writes
  Matroska (raw RGBA 960×540 letterboxed by DAR, f32 stereo 48 kHz) with
  per-block timestamps; audio goes to a `decsat_audio` PCM player and the
  pictures follow its clock (the wall clock without sound). ffmpeg that
  stops is restarted (a stream still scrambled at first). Pictures and
  sound run in separate ffmpegs on the same `-copyts` clock: in one, the
  scheduler holds pictures back to stay level with the sound, and sound PES
  of 0.7–0.9 s (narrow QO-100 carriers) left its output falling ever further
  behind the stream (underruns, dropped pictures), whatever the codec.

## 5. FEC — the heavy part

- **LDPC**: DVB-S2 (EN 302 307-1) + S2X (EN 302 307-2) parity-check matrices. Frame lengths 64800 (normal), 16200 (short), 32400 (S2X medium). Rates from 1/4 … 9/10 (S2) plus the many S2X rates (e.g. 13/45, 9/20, 11/20, 26/45, 28/45, 23/36, 25/36, 13/18, 90/180 …). Layered/min-sum decoder with normalized min-sum, a few iterations, early-stop on BCH/parity. Port structure + the rate tables from **gr-dvbs2rx** / **leansdr** (GPL-3), re-expressed in Rust.
- **BCH**: outer code, t = 8/10/12 correctable, GF(2^16)/(2^14)/(2^15) per frame length.
- **Interleaver**: column-twist bit interleaver for 8PSK+ (S2) and the S2X variants.
- **Demapper**: Gray-mapped QPSK/8PSK, and the APSK ring constellations (16/32/64/128/256APSK) with the ring ratios γ per MODCOD from the spec tables; soft LLRs (approx-LLR with per-ring scaling). pi/2-BPSK for VL-SNR.

Verification: compare our encode→decode and demap/LLR against vectors generated by gr-dtv (TX) and gr-dvbs2rx (RX) for each MODCOD. Reference clones are git-ignored; vectors are generated locally (CI can regenerate small ones or carry committed golden vectors that contain no third-party code).

## 6. GSE / IP (the headline feature, per dontlookup)

After BBFRAMEs exist, GS-mode payload is GSE. Implement:
- Standard GSE (EN 301 545 / TS 102 606): Start/End fragment flags, 1-byte vs no fragment-id, length field, LT (label type) 6B/3B/broadcast/reuse, PROTOCOL-TYPE / extension headers, total-length + CRC-32 on reassembly.
- **Proprietary variants** (from dontlookup, MIT): (a) non-standard **2-byte header-length** field (`hdrlen-2`); (b) **split fragment-id** = 6-bit frag-id + 2-bit counter instead of 8-bit. → run the 4 combinations and let the user/validator pick the one that yields valid IP (IP-header checksum + sane lengths).
- **Blind IP search** fallback: scan BBFRAME payload byte offsets for an IPv4 header whose checksum validates (dontlookup's approach) when framing is unknown; also a byte-pair-swap pass.
- Reassemble fragments per frag-id → IP datagram → **PCAP** (DLT_RAW or DLT_EN10MB with a synthetic MAC) + live stats (per src/dst, protocol, pps, bps). TS-mode handled in `decsat-ts`.

## 7. Input / output

- **Input:** HackRF live via `libhackrf` FFI (preferred; a `libhackrf.dll` is already present on this PC) — optionally SoapySDR later. *(2026-10-18: a second live receiver, the RigExpert **Fobos SDR** — `decsat-io::fobos`, feature `fobos`, on by default — through RigExpert's C library loaded at run time with `libloading`: `fobos_sdr_*` (agile firmware) or `fobos_rx_*` (stock). Not SoapySDR: the PothosSDR module is built with MSVC and a MinGW host cannot load it. The GUI's live radio is an enum (`radio::Live`) over the two; both share the tuning and LNB LO.)* *(2026-10-19: a third, the Airspy Mini / R2 — `decsat-io::airspy`, feature `airspy`, pure Rust through `libairspy-rs` on `nusb`, bias tee forced off. With it: 📷 snapshots of the band, a CSV session log, PCAP rotation (`fec::set_pcap_rotate_minutes`, a process-wide setting), and satellite names from NIT/RCS orbital positions (`apps/decsat-gui/src/orbit.rs`).)* IQ files: HackRF `cs8` (int8 I/Q), `cs16`, `cf32`. Center-freq / sample-rate / gain in config; LNB LO offset handling for Ku.
- **Output:** `.pcap` for IP; `.ts` for transport; GUI panels; CSV/JSON metrics.
- **Remote (decided 2026-11-08):** a radio on one machine, DecSAT on another, in `crates/decsat-remote` and `apps/decsat-server`; wire format in [REMOTE.md](REMOTE.md). Dumb mode (IQ) and smart mode (decoding on the server), one client at a time, or shared mode (fixed radio, users add decoders and camp on others'). One TCP connection with priority queues. Own protocol, not SDR++'s. Smart mode runs every decoder (decided 2026-11-21): cards, sound (Opus, through a per-thread `decsat_audio::route`), Wireshark feeds (`wireshark::set_route`) and the files decoders write (a folder per VFO on the server, tailed and sent to the owner) all come back to the client; a shared server records nothing. Password optional and no encryption: VPN or SSH tunnel over the internet.

## 8. Platform, build, release

- Windows 11 primary, Linux x86_64 too. egui/eframe with the **glow** (OpenGL) renderer (as DecDRM — keeps the Rust-version floor sane). `rustfft` for DSP.
- Rust throughout, with two C libraries (2026-10-10), there being no mature Rust decoders for them: **libopus** (BSD; `third_party/opus`, xiph/opus v1.6.1, built by CMake in `decsat-opus-sys`, as DecDRM) and **libxaac**'s decoder (Apache-2.0, GPL-3-compatible; `third_party/libxaac`, ittiam-systems v0.1.13, built by `cc` from its own CMake source lists in `decsat-xaac-sys`) for AAC with SBR and PS. FDK-AAC, which DecDRM decodes with, is not used: its licence is not GPL-compatible. A build needs CMake and a C compiler; CI checks out submodules.
- Portable static-CRT exes in `exe/` + attached to GitHub releases; CI on GitHub Actions (Linux+Windows tests, clippy, smoke); release.yml drafts portable exes from a pushed tag. See memory [[feedback-release-and-ci]].
- Repo: public `CasualArclamp/DecSAT` (DecDVB until 2026-10-10; GitHub forwards the old name), **GPL-3.0-or-later**. Commit identity `Arclamp <45412977+CasualArclamp@users.noreply.github.com>`.

## 9. Milestones

- **M0 — skeleton**: workspace builds; core types + MODCOD/FECFRAME tables; config; IQ-file + HackRF source; CLI prints samples; GUI shows raw IQ constellation + spectrum. CI green. *(local git; create public repo at end of M0/M1.)*
- **M1 — acquisition & PL**: RRC + timing (Gardner) + carrier recovery; SOF/PLS correlation; PLHEADER decode (MODCOD, FECFRAME, pilots); PL descramble; pilot phase tracking. Output: locks on a signal, prints MODCOD per frame, clean constellation. *(Done 2026-10-08.)*
- **M1b — wideband + VFOs + Identify** *(added 2026-10-08, see §3a/§3b)*: DDC (NCO mix + decimating filter) and AGC; engine restructured into a wideband front end feeding N VFO worker threads behind a `Decoder` trait; carrier detection across the span; the **Identify** decoder (symbol rate, roll-off, constellation order, DVB-S2/S2X identification); an S2 PLFRAME generator in `synth` so all of it can be tested on realistic signals; GUI rebuilt around a big spectrum + waterfall with draggable VFOs and a side bar; live HackRF. Needs no FEC, so it lands first and is usable on its own as a carrier survey tool.
- **M2 — FEC core**: demap→LLR + LDPC + BCH for the common MODCODs (QPSK/8PSK, normal+short); BBHEADER + CRC-8; emit valid BBFRAMEs. Verified vs reference vectors. *(Done 2026-10-08 for all 21 S2 codes; verified end to end against our own encoder, with the conventions — interleaver, BCH, BB scrambler, CRC-8 — cross-checked against gr-dvbs2rx and the standard. Live-signal confirmation pending.)*
- **M3 — full MODCOD coverage**: 16/32/64/128/256APSK, all S2 + S2X rates, medium frame, VL-SNR + pi/2-BPSK. *(2026-10-08: the S2X FEC layer and the S2X physical layer for normal and short frames are done — every Table 17a MODCOD decodes end to end; VL-SNR with medium FECFRAMEs too, from about 0 dB Es/N0 — the PL sync, not the codes, sets that floor.)*
- **M4 — GSE → IP → PCAP + TS**: standard + proprietary GSE variants, reassembly, PCAP + live stats; TS-mode extraction. (Headline.)
- **M5 — S2X framing & ACM polish**: superframe (Annex E), multistream/ISI filtering, gold-code index, ACM/VCM across changing MODCODs, SNR estimate per frame. *(2026-10-15, from a live Newtec hub outbound on Eutelsat 172B: done — the S2X low roll-offs (RO alternating with `11`), GSE-HEM and GSE-Lite, every ISI to its own stage (TS, transport packets in a generic stream, GSE, GSE-HEM; `decsat-engine::streams`), super-frames found, read and stripped for formats 0 and 1 (`decsat-frame::superframe`, `decsat-engine::superframe`; formats 2–7 named only), a per-terminal ACM table from the GSE labels. Beyond the plan, Rory's choices the same day: a DVB-RCS signalling reader for a hub's outbound (`decsat-ts::rcs`) and a return-pool tracker (`tdma::pool`, its own TDMA-mode decoder *Return pool*) whose frame is matched against an outbound VFO's RCS timing, and the hub's private burst plan (D1h, `decsat-ts::newtec`, reverse-engineered 2026-10-16) read and lined up on the pool — in frequency, then in time (every VFO timed by the receiver's sample clock; the plan's arrivals fitted to a line; the lead found by correlating the plan with the pool slot by slot and bin by bin: 295 ms on 172B), each planned burst boxed on the pool's own waterfall and each terminal's C/N measured; then (Rory, 2026-10-16) every burst demodulated live in the pool VFO — the plan passed between VFOs inside the engine (`plan_feed`), bursts cut from a ring of the pool's baseband and demodulated on worker threads (`tdma::pool_bursts`, `tdma::burst_demod`), per terminal MER, carrier and timing on the Return pool card, `.rbursts` files on Record, `decsat decode --decoder pool --plan-from` for unattended checks. Not done: RCS2 tables over GSE (types named only), decoding the return bursts' waveform.)*
- **M6 — modulator (TX)**: full encode chain → HackRF TX / IQ file; scripted ACM MODCOD schedules; end-to-end loopback test.
  *Started 2026-10-11 with Rory's choices:* DVB-S2/S2X **DATV from an MPEG-TS** first (a file paced by its PCRs, a UDP stream from ffmpeg/OBS, or the test stream; null packets fill the channel); output to the **HackRF live** and to **IQ files**; used **into a cable/dummy load only**; controlled from a **GUI transmit panel** (`decsat tx` for files). Safety: the HackRF transmits only when the panel is armed and Transmit pressed; TX VGA starts at 0 dB and the amplifier off every time; antenna power never; the radio is put back to off on Stop, closing or quitting; a HackRF receive session is stopped first (half duplex). Claude never keys the radio itself: checks are by IQ file and loopback through DecSAT's own receiver. ACM schedules and GSE/IP payloads come later.
- **TX app** *(2026-11-03, with the user's choices: layout A of the
  mockups, AV1 to AOM's spec, GPU encoders first, pilots on and normal
  frames for QO-100)*: `decsat-tx`, a transmitter of its own beside the
  receiver, laid out like DecDVB-T's (`apps/decsat-tx` on the library
  `crates/decsat-tx`). A camera and microphone (DirectShow; V4L2/ALSA
  elsewhere), a video file, a `.ts`, UDP or the test pattern; ffmpeg as a
  child process encodes live (H.264, H.265, H.266/VVC, AV1, MPEG-2; NVENC,
  AMF, Quick Sync or the CPU, each tried at start-up) into a TS at
  `-muxrate` 0.2 % under the channel's rate, PIDs as BATC asks (PMT 4095,
  video 256, audio 257); the reader keeps a live source's ring near 0.45 s
  (nulls dropped above it) and the modulator sends nulls when it is empty.
  Encoder defaults follow QO-100 captures from PlutoDVB2 (November 2026):
  H.265 reaches 720p30 from about 430 kbit/s of video, a key frame every
  5 s (AV1 2 s), AAC 48k stereo, PAT/PMT 400 ms, PCR 20 ms, 15 % overhead
  so the multiplex keeps some nulls. The 333 and 500 kS presets are what
  was received on the air (QPSK 3/5, short frames, no pilots; `qo100.rs`).
  While transmitting the MODCOD, frame size, pilots and frequency can change:
  the modulator takes the new format at the next PLFRAME with no break in
  the carrier, an encoder restarts at the new TS rate (nulls meanwhile), and
  a retune stays within 10 MHz of where it was keyed and, on QO-100, on the
  transponder and off the beacon.
  The in-app TV player decodes in software unless GPU decode is ticked: with
  `-hwaccel auto` a 720p30 HEVC capture from QO-100 came out at 23 pictures a
  second, its sound running dry, where software held 30.
  Audio is AAC-LC, HE-AAC, Opus or MP2. HE-AAC (which ffmpeg cannot encode:
  no SBR in its own AAC, libfdk_aac not GPL-compatible) comes from libxaac's
  encoder: a second ffmpeg captures PCM, ADTS frames go to the main ffmpeg's
  stdin and it copies them into the TS.
  QO-100 presets from BATC's 2021 bandplan V3 and its conference page, each
  value cited in `qo100.rs`; the bandplan's limits checked. **AV1:** neither
  ffmpeg's TS muxer nor its demuxer (9.0) knows AOM's "Carriage of AV1 in
  MPEG-2 TS" (v1.0.1), so `decsat_ts::av1` does it: on transmit the PMT gets
  the `AV01` registration and AV1 video descriptors, every OBU a start code
  with emulation prevention, one temporal unit per PES (SVT-AV1 runs its
  low-delay structure, one shown frame per unit), the PCR moved into
  payload-less packets at its own place and corrected by the output's lead,
  nulls giving way; on receive the player takes the PID out, undoes it, and
  hands ffmpeg the video as IVF on a second input (localhost TCP, `-copyts`
  for sync). The M6 safety rules are kept as they are, with DecDVB-T's arm
  gate: one file (`radio.rs`) opens the radio, only with an `ArmedProof`
  that only `arm.rs` makes (a test reads the sources); `DECSAT_TX_NO_RADIO`
  refuses it. Checked by IQ file and DecSAT's receiver for every codec from
  the webcam; not yet on the air.
- **T — TDMA** *(2026-10-14, §3c)*: T1 analyser (bursts, layout, slots, frame, terminals) and T2 per-burst demodulation through the layout — done, on the live IS-19 group; T3 payload decoding next.
- **N — network IQ** *(2026-11-03, copied from DecLAB's `declab_io::net`)*: `decsat_io::net`, raw IQ over TCP (connect or listen) or UDP, so radios DecSAT has no driver for come in through the program that drives them (the user's SDRplay RSPduo, through SDR++'s IQ Exporter). int8/int16/int32 scaled as SDR++ scales them; rtl_tcp recognised from its `RTL0` header and tuned through `NetIqControl::tune` (DecSAT's `IqSource` has no retune). The stream carries no rate or frequency: the GUI's *Network IQ* window takes the rate, the sender's frequency and the LNB LO; `describe()` shows the rate measured after 2 s. While nothing arrives a read returns 256 samples of silence every 100 ms, so the engine never blocks. The wideband sweep refuses it (DecSAT cannot tune the sender). `decsat decode --net URL --iq TYPE --rate HZ`. Checked on the simulated DVB-S carrier over TCP: QPSK 3/4 locks at Es/N0 14.2 dB, as from the file (14.1).
- **N2 — SDR++ server** *(2026-12-03)*: `decsat_io::sdrpp`, a client for `sdrpp --server` (its protocol read from SDR++'s `server.cpp`, `sdrpp_server_client.cpp` and `smgui.cpp`, GPL-3.0). Two parts: `SdrppControl` is the connection (rate, tuning, the server's menu as a list of widgets, set by label) and `SdrppSource` is the started radio, so the menu can be set while the radio is stopped, which is when most SDR++ sources allow a change of source or rate. Every menu action asks for the menu back (SDR++ does so only for marked widgets): the GUI then shows what the server made of the value. A source keeps its start rate; the GUI starts a new one when the server's rate changes. Zstandard through the `zstd` crate that `decsat-remote` already brings in. The wideband sweep refuses it. Not offered by `decsat-server`. `decsat decode --sdrpp HOST [--sdrpp-mhz F] [--sdrpp-set LABEL=VALUE]`. Checked against SDR++ on the same machine (its Network source fed by `net_send`): the 32APSK carrier of `tests/decdvb-scene_8Msps.cs8` locks as int16, as int8 and as float32 with Zstandard.
- **C — Inmarsat-C** *(2026-12-04 to 2026-12-05, §3f; done)*: the STD-C forward channels (NCS common channel and LES TDMs) on a VFO: frame layer, demodulator, detection by Identify and `decsat scan --decode`, packets, messages and EGC, and the content classifier (IA5, ITA2, 8-bit text, binary formats, likely encrypted), in that order.
- **M7 — GUI polish + release**: stream table, ACM timeline, per-MODCOD constellation, throughput; portable exe + first public release.

## 10. Testing

- Unit tests per crate (FEC encode↔decode round trips, GSE reassembly, CRC, mapper/demapper symmetry).
- Golden vectors (committed, self-generated — no third-party source in the repo) for LDPC/BCH/mapping.
- Loopback: modulator → demodulator in-process and over a HackRF TX→RX cable, across MODCODs and roll-offs.
- Live: Rory tests against QO-100 / real carriers himself. Keep heavy sweeps on CI.

## Appendix A — where to look in the reference code

Clones live in `reference/` (git-ignored). `gr-dvbs2rx`'s `lib/` maps almost
one-to-one onto our crates, so each milestone knows where to read first:

| Our crate / milestone | gr-dvbs2rx files |
|---|---|
| `decsat-dsp` timing (M1) | `symbol_sync_cc_impl.cc`, `delay_line.h` |
| `decsat-dsp` carrier (M1) | `pl_freq_sync.cc/.h`, `rotator_cc_impl.cc` |
| `decsat-frame` PL sync (M1) | `pl_frame_sync.cc/.h`, `plsync_cc_impl.cc` |
| `decsat-frame` PLS decode (M1) | `pl_signaling.cc`, `reed_muller.cc` — the 64-bit PLS code is a **Reed–Muller** code |
| `decsat-frame` descramble (M1) | `pl_descrambler.cc`, `pl_defs.h` |
| `decsat-fec` demap/LLR (M2–M3) | `xfecframe_demapper_cb_impl.cc`, `qpsk.h`, `psk.hh`, `qam.hh`, `pi2_bpsk.cc` |
| `decsat-fec` LDPC (M2–M3) | `ldpc_decoder_bb_impl.cc`, `dvb_s2_tables.hh` (55 KB), `dvb_s2x_tables.hh` (131 KB) |
| `decsat-fec` BCH (M2) | `bch.cc`, `gf.cc`, `gf_util.h`, `reed_solomon_error_correction.hh` |
| `decsat-fec` params (M2) | `fec_params.cc` — K/N per MODCOD |
| `decsat-frame` BBHEADER (M2) | `bbdeheader_bb_impl.cc`, `bbdescrambler_bb_impl.cc`, `crc.h` |

`leansdr`'s `dvbs2.h` is the compact alternative worth comparing for
acquisition behaviour at low SNR. `gr-dtv` is the modulator reference for M6.

Those directories are untrusted downloaded code: read them, never build or run
them as part of DecSAT's own test loop.

## Appendix B — GSE wire format

Recorded here so M4 does not have to re-derive it. Cross-checked against the
Kaitai definitions in `dontlookup/parser/parsers/gse/*.ksy` (MIT) and ETSI
TS 102 606.

Every GSE packet starts with a 2-byte header, big-endian bit order:

```
 bit  15 14 | 13 12 | 11 ........ 0
      S  E  |  LT   |  GSE_LENGTH (12 bits)
```

`S`/`E` taken together as a 2-bit value:

| value | name   | S | E | meaning                   |
|-------|--------|---|---|---------------------------|
| 0     | middle | 0 | 0 | a middle fragment         |
| 1     | end    | 0 | 1 | the last fragment         |
| 2     | start  | 1 | 0 | the first fragment        |
| 3     | whole  | 1 | 1 | an unfragmented PDU       |

`LT` (label type): `0` = 6-byte label, `1` = 3-byte label, `2` = broadcast (no
label), `3` = re-use the previous label.

**Padding:** `S/E == middle (0b00)` *and* `LT == 0b00` *and* `GSE_LENGTH == 0`
means the rest of the BBFRAME data field is padding — stop parsing the frame.

Body by type (all after the 2-byte header):

| type   | fields                                                                   |
|--------|--------------------------------------------------------------------------|
| start  | `frag_id` u8, `total_length` u16, `protocol_type` u16, label (6/3/0 B), data |
| middle | `frag_id` u8, data                                                       |
| end    | `frag_id` u8, data, `crc32` u32 (last 4 bytes)                           |
| whole  | `protocol_type` u16, label (6/3/0 B), data                                |

Note that **whole** carries no `frag_id` and no CRC, and **middle**/**end**
carry no protocol type or label — those come from the matching *start*
fragment, keyed by `frag_id`.

### The four variants to try

Two independent deviations, so four parsers, exactly as dontlookup does. Run
them all and accept whichever yields a valid IP header (checksum + sane
lengths):

1. **Length meaning.** *Standard*: `GSE_LENGTH` counts every byte after the
   2-byte header. *`hdrlen`*: `GSE_LENGTH` counts the 2-byte header **as
   well**, so the body is `GSE_LENGTH − 2` bytes (`gse_hdrlen.ksy`:
   `size: gse_length-2`). *(Corrected in M4: this note first said "the PDU
   only", which the Kaitai source does not support.)*
2. **Fragment id.** *Standard*: `frag_id` is a plain u8. *`split`*: that byte is
   a 6-bit `frag_id` plus a 2-bit continuity counter.

A fifth, `hdrlen_unsafe`, is `hdrlen` that also ignores `LT` — more permissive,
accepting packets a label-type check would discard. Worth having as a last
resort.

### Fallbacks when framing is unknown

- **Blind IPv4 search**: scan every byte offset of the BBFRAME data field for a
  header whose IHL, total length and checksum all agree.
- **Byte-pair swap**: some captures arrive 16-bit byte-swapped; re-run the
  parsers over a pair-swapped copy.

## Appendix C — TS mode

TS-mode BBFRAMEs carry 188-byte MPEG-TS packets with the sync byte replaced per
the BBHEADER's `SYNC`/`SYNCD` fields, and optional null-packet deletion (NPD).
dontlookup also implements two CRC variants seen in the wild — "Generic" and
"Newtec" — which `decsat-ts` should offer alongside the standard handling.

