<!-- made by CasualArclamp -->
# Test signals

These are synthetic IQ captures. Use them to try DecSAT without a dish. The
captures are not in git. They are hundreds of MB, and the generator makes
the same captures each time. Build them here with this command:

```bash
decsat test-signals tests
```

| File | Rate | What is in it |
|------|------|---------------|
| `decsat-scene_8Msps.cs8` | 8 MS/s, 4 s | A HackRF-style span. DVB-S2 CCM carries IP over GSE. A DVB-S2/S2X ACM carrier (QPSK → 32APSK) carries MPEG-TS. A TPC 2964 modem carrier carries IP over HDLC. The span also has DVB-S QPSK 3/4 and a CW tone. |
| `decsat-cid_3360000sps.cs8` | 3.36 MS/s, 30 s | A DVB-S2 QPSK 1/2 carrier (1.12 MBd at +700 kHz) that carries the test transport stream. A DVB-CID is 27.5 dB below it. The DVB-CID gives the identifier `75:00:06:B0:FF:FF:01:AC:07` and the position 12°45.9′S 23°34.45′E (the examples in ETSI TS 103 129). It also gives a telephone number and a text. |

Open one of the files in the GUI (Open IQ…). DecSAT reads the sample rate
from the file name. Then click a carrier. Alternatively, decode a file from
the command line, for example:

```bash
decsat decode tests/decsat-cid_3360000sps.cs8 --decoder cid --offset 700000 --bandwidth 1500000
```

A CID frame has a duration of 17.8 s at 224 kchip/s. Thus the 30 s capture
contains one full frame: the identifier and the position. The telephone
number and the text come in later frames. For all six frames (approximately
110 s), use this command:

```bash
decsat cid tests/decsat-cid-long_3360000sps.cs8 --seconds 110
```

`decsat cid --help` lists the other options: identifier, position,
telephone, text, CID level and the Es/N0 of the host.
