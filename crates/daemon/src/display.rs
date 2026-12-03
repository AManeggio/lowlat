//! Display commands for the host shell.
//!
//! Windows uses the virtual display driver's controller. macOS lists and
//! temporarily selects the modes of real displays through Quartz.

/// Run a display command and end the process with its outcome: 0 done, 1
/// refused, 2 a command line not understood.
#[cfg(windows)]
pub(crate) fn main(args: &[String]) -> ! {
    std::process::exit(lowlat_vdd_ctl::cli::run("lowlatd display", args))
}

/// The commands, named for a person who asks with nothing: the Windows
/// driver's.
#[cfg(target_os = "linux")]
const USAGE: &str = "usage:
  lowlatd display list
  lowlatd display add WxH[@Hz] [--restore] [--slot N]
  lowlatd display hold WxH[@Hz] [--slot N] [--for SECONDS]
  lowlatd display remove SLOT
  lowlatd display mode SLOT WxH[@Hz]
  lowlatd display modes [add|remove WxH@Hz]
  lowlatd display gpu [auto|VVVV:DDDD]
  lowlatd display pointer [hardware|drawn]
  lowlatd display edid [FILE|none]";

/// Off Windows there is no driver: no command line is answered with the
/// commands, any other refused.
#[cfg(target_os = "linux")]
pub(crate) fn main(args: &[String]) -> ! {
    if args.is_empty() {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    eprintln!("lowlatd display: the virtual displays are the Windows driver's; there is none here");
    std::process::exit(1)
}

#[cfg(target_os = "macos")]
pub(crate) async fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use lowlat_host::display::modes;
    use std::time::Duration;

    const USAGE: &str = "usage:
  lowlatd display modes [display-ID]
  lowlatd display hold DISPLAY-ID WIDTHxHEIGHT[@HZ] [--for SECONDS]";

    if args.is_empty() || args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }

    if let [command, tail @ ..] = args {
        match (command.as_str(), tail) {
            ("modes", [] | [_]) => {
                let (id, current, modes) = modes::list(tail.first().map(String::as_str))?;
                println!("{id} available pixel modes (* current):");
                for mode in modes {
                    let marker = if mode == current { "*" } else { " " };
                    println!("{marker} {mode}");
                }
                return Ok(());
            }
            ("hold", [output, mode, rest @ ..]) => {
                let duration = match rest {
                    [] => None,
                    [flag, seconds] if flag == "--for" => Some(Duration::from_secs(
                        seconds
                            .parse::<u64>()
                            .ok()
                            .filter(|&n| n > 0)
                            .ok_or("--for expects a positive number of seconds")?,
                    )),
                    _ => return Err(USAGE.into()),
                };
                let (display, mode) = modes::set(Some(output), mode.parse()?)?;
                println!("Holding {display} at {mode}. Ctrl-C ends the hold.");
                if let Some(duration) = duration {
                    tokio::select! {
                        result = tokio::signal::ctrl_c() => result?,
                        () = tokio::time::sleep(duration) => {},
                    }
                } else {
                    tokio::signal::ctrl_c().await?;
                }
                return Ok(());
            }
            _ => {}
        }
    }
    Err(USAGE.into())
}
