// made by CasualArclamp
//! `decsat decode --sdrpp`: an SDR++ server (`sdrpp --server`) as the radio.
//!
//! The server keeps its radio's settings (source, sample rate, gains) and
//! shows them as a menu; `--sdrpp-menu` prints it and `--sdrpp-set` changes
//! a widget by the label printed there.

use anyhow::{Context, Result};
use clap::Args;
use decsat_io::sdrpp::menu;
use decsat_io::{IqSource, SdrppControl, SdrppSample, SdrppSettings, SdrppSource};

#[derive(Args, Debug, Clone)]
pub struct SdrppArgs {
    /// Live from an SDR++ server (`sdrpp --server`) instead: HOST or
    /// HOST:PORT (port 5259 if none). The sample rate is the server's.
    #[arg(long)]
    pub sdrpp: Option<String>,
    /// The frequency to tune the server's radio to, MHz. Without it the
    /// server stays where it is.
    #[arg(long)]
    pub sdrpp_mhz: Option<f64>,
    /// Samples on the link: int8, int16 or float32. The server scales each
    /// buffer to its peak first.
    #[arg(long, default_value = "int16")]
    pub sdrpp_iq: String,
    /// Zstandard compression on the link.
    #[arg(long)]
    pub sdrpp_zstd: bool,
    /// Print the server's menu: each widget's label, value and range.
    #[arg(long)]
    pub sdrpp_menu: bool,
    /// Set a widget of the server's menu before the start: LABEL=VALUE, the
    /// label as --sdrpp-menu prints it. A combo takes an item's number or
    /// text. Repeat for more; they apply in order.
    #[arg(long = "sdrpp-set", value_name = "LABEL=VALUE")]
    pub sdrpp_set: Vec<String>,
}

/// Connect, apply the settings and start the server's radio.
pub fn open(a: &SdrppArgs, addr: &str) -> Result<SdrppSource> {
    let sample = SdrppSample::parse(&a.sdrpp_iq)
        .with_context(|| format!("--sdrpp-iq {}: int8, int16 or float32", a.sdrpp_iq))?;
    let control = SdrppControl::connect(addr)?;
    for set in &a.sdrpp_set {
        // A label can hold '=' ("Gain=##x" does not occur, but "##a=b"
        // could): the value is what follows the last one.
        let (id, text) = set
            .rsplit_once('=')
            .with_context(|| format!("--sdrpp-set {set}: LABEL=VALUE"))?;
        let value = menu::value_for(&control.menu().1, id, text)?;
        control.action_wait(id, &value)?;
    }
    if a.sdrpp_menu {
        println!("SDR++ server {} menu:", control.addr());
        for line in menu::describe(&control.menu().1) {
            println!("  {line}");
        }
    }
    let src = SdrppSource::start(
        &control,
        &SdrppSettings {
            addr: addr.to_string(),
            sample,
            compression: a.sdrpp_zstd,
            center_hz: a.sdrpp_mhz.map_or(0.0, |m| m * 1e6),
        },
    )?;
    println!("live from {}", src.describe());
    Ok(src)
}
