//! screen-cast: Miracast sink application. Only the command-line skeleton exists yet.

#![forbid(unsafe_code)]

use anyhow::bail;
use screen_cast_core::Config;

const USAGE: &str = "usage: screen-cast [doctor]";

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();

    // Arguments are matched by hand: the CLI has one subcommand so far.
    let args: Vec<String> = std::env::args().skip(1).collect();
    tracing::debug!(?args, "parsed arguments");

    match args.as_slice() {
        [] => {
            let config = Config::default();
            println!("screen-cast {}", env!("CARGO_PKG_VERSION"));
            println!("device name: {}", config.device_name);
            println!("{USAGE}");
        }
        [cmd] if cmd == "doctor" => println!("doctor: not implemented yet"),
        _ => {
            eprintln!("{USAGE}");
            bail!("unknown arguments: {}", args.join(" "));
        }
    }
    Ok(())
}
