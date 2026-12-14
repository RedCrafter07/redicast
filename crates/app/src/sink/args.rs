//! Options of `redicast sink`, parsed by hand like the rest of the command line.

use std::net::Ipv4Addr;
use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
pub struct SinkArgs {
    /// Address of the source, which listens for the RTSP connection.
    pub source: Ipv4Addr,
    /// Local address the RTP stream is received on.
    pub bind: Ipv4Addr,
    /// Append-only RTSP transcript, if asked for.
    pub transcript: Option<PathBuf>,
}

/// Parses `--source <ipv4> --bind <ipv4> [--transcript <file>]`, in any order.
pub fn parse(args: &[String]) -> Result<SinkArgs, String> {
    let mut source = None;
    let mut bind = None;
    let mut transcript = None;
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--source" => set_once(&mut source, flag, parse_unicast(value)?)?,
            "--bind" => set_once(&mut bind, flag, parse_unicast(value)?)?,
            "--transcript" => {
                if value.is_empty() {
                    return Err("--transcript needs a file name".to_owned());
                }
                set_once(&mut transcript, flag, PathBuf::from(value))?;
            }
            other => return Err(format!("unknown option: {other}")),
        }
    }
    Ok(SinkArgs {
        source: source.ok_or("--source is required")?,
        bind: bind.ok_or("--bind is required")?,
        transcript,
    })
}

fn parse_ipv4(value: &str) -> Result<Ipv4Addr, String> {
    value
        .parse()
        .map_err(|_| format!("not an IPv4 address: {value}"))
}

/// An address one host can send from or bind to. Unspecified binds every
/// interface, so any LAN host could feed the decoder; multicast and broadcast
/// would make udpsrc join a group or accept a broadcast. Subnet broadcast
/// addresses need a netmask to detect, so they are not caught here.
fn parse_unicast(value: &str) -> Result<Ipv4Addr, String> {
    let addr = parse_ipv4(value)?;
    if addr.is_unspecified() || addr.is_multicast() || addr.is_broadcast() {
        return Err(format!("not a unicast IPv4 address: {value}"));
    }
    Ok(addr)
}

fn set_once<T>(slot: &mut Option<T>, flag: &str, value: T) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("{flag} is given twice"));
    }
    *slot = Some(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_the_required_pair_in_either_order() {
        let got = parse(&args(&["--bind", "10.0.0.2", "--source", "192.168.173.80"])).unwrap();
        assert_eq!(
            got,
            SinkArgs {
                source: Ipv4Addr::new(192, 168, 173, 80),
                bind: Ipv4Addr::new(10, 0, 0, 2),
                transcript: None,
            }
        );
    }

    #[test]
    fn parses_the_transcript_path() {
        let got = parse(&args(&[
            "--source",
            "10.0.0.1",
            "--bind",
            "10.0.0.2",
            "--transcript",
            "rtsp.log",
        ]))
        .unwrap();
        assert_eq!(got.transcript, Some(PathBuf::from("rtsp.log")));
    }

    #[test]
    fn missing_values_and_missing_options_are_errors() {
        assert_eq!(parse(&args(&[])), Err("--source is required".to_owned()));
        assert_eq!(
            parse(&args(&["--source", "10.0.0.1"])),
            Err("--bind is required".to_owned())
        );
        assert_eq!(
            parse(&args(&["--source", "10.0.0.1", "--bind"])),
            Err("--bind needs a value".to_owned())
        );
    }

    #[test]
    fn bad_addresses_are_errors() {
        for bad in [
            "",
            "example.com",
            "10.0.0",
            "10.0.0.256",
            "::1",
            "10.0.0.1/24",
        ] {
            let got = parse(&args(&["--source", bad, "--bind", "10.0.0.2"]));
            assert_eq!(got, Err(format!("not an IPv4 address: {bad}")), "{bad:?}");
        }
    }

    #[test]
    fn unspecified_multicast_and_broadcast_addresses_are_errors_for_both_flags() {
        for bad in ["0.0.0.0", "224.0.0.1", "239.255.255.250", "255.255.255.255"] {
            let source = parse(&args(&["--source", bad, "--bind", "10.0.0.2"]));
            assert_eq!(
                source,
                Err(format!("not a unicast IPv4 address: {bad}")),
                "--source {bad}"
            );
            let bind = parse(&args(&["--source", "10.0.0.1", "--bind", bad]));
            assert_eq!(
                bind,
                Err(format!("not a unicast IPv4 address: {bad}")),
                "--bind {bad}"
            );
        }
    }

    #[test]
    fn unknown_and_repeated_options_are_errors() {
        assert_eq!(
            parse(&args(&[
                "--source", "10.0.0.1", "--bind", "10.0.0.2", "--port", "1"
            ])),
            Err("unknown option: --port".to_owned())
        );
        assert_eq!(
            parse(&args(&[
                "--source", "10.0.0.1", "--source", "10.0.0.3", "--bind", "10.0.0.2"
            ])),
            Err("--source is given twice".to_owned())
        );
        assert_eq!(
            parse(&args(&[
                "--source",
                "10.0.0.1",
                "--bind",
                "10.0.0.2",
                "--transcript",
                ""
            ])),
            Err("--transcript needs a file name".to_owned())
        );
    }
}
