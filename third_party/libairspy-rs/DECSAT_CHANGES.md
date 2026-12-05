# DecSAT changes to libairspy-rs 0.2.1

This folder is libairspy-rs 0.2.1 from crates.io
(https://github.com/jasonherald/libairspy-rs, BSD-3-Clause AND MIT).
The workspace `Cargo.toml` uses it through `[patch.crates-io]`.

One change, in `src/device.rs`:

- The device list also takes USB ID `38AF:0001`. This is the HydraSDR
  RFOne's registered ID from firmware 1.0.2 on. The vendor protocol does
  not change.

Remove this folder and the patch entry when a crates.io release opens that
ID.
