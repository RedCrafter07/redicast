//! Redicast: Miracast sink application. The commands so far: the bare
//! skeleton, `sink` (receive a stream from a source) and a `doctor` stub.

#![forbid(unsafe_code)]

use anyhow::bail;
use redicast::sink;
use redicast_core::Config;

const USAGE: &str =
    "usage: redicast [doctor | sink --source <ipv4> --bind <ipv4> [--transcript <file>]]";

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();

    // Arguments are matched by hand: the CLI has few subcommands so far.
    let args: Vec<String> = std::env::args().skip(1).collect();
    tracing::debug!(?args, "parsed arguments");

    match args.as_slice() {
        [] => {
            let config = Config::default();
            println!("redicast {}", env!("CARGO_PKG_VERSION"));
            println!("device name: {}", config.device_name);
            println!("{USAGE}");
        }
        [cmd] if cmd == "doctor" => println!("doctor: not implemented yet"),
        [cmd, rest @ ..] if cmd == "sink" => sink::run(rest)?,
        _ => {
            eprintln!("{USAGE}");
            bail!("unknown arguments: {}", args.join(" "));
        }
    }
    Ok(())
}
