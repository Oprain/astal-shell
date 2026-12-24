use astal_notifd::{
    dbus::{Daemon, DaemonOptions, ctl_call},
    protocol::NotifdSnapshot,
};
use glib::variant::ToVariant;
use serde_json::{Value, json};
use std::process::ExitCode;

const USAGE: &str = "\
astal-notifd [--default-timeout <ms>] [--max-history <n>] [--replace]
astal-notifd --version
astal-notifd ctl <status|list|dnd|dismiss|clear|toggle-center|invoke> [args]";

fn parse_options(args: &[String]) -> Result<DaemonOptions, String> {
    let mut options = DaemonOptions {
        default_timeout_ms: 5000,
        max_history: 100,
        replace: false,
    };
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--default-timeout" => {
                index += 1;
                let value = args.get(index).ok_or("missing --default-timeout value")?;
                options.default_timeout_ms = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --default-timeout: {value}"))?;
                if options.default_timeout_ms > 600_000 {
                    return Err("--default-timeout must be <= 600000 ms".into());
                }
            }
            "--max-history" => {
                index += 1;
                let value = args.get(index).ok_or("missing --max-history value")?;
                options.max_history = value
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --max-history: {value}"))?;
                if options.max_history < 1 {
                    return Err("--max-history must be >= 1".into());
                }
            }
            "--replace" => options.replace = true,
            unknown => return Err(format!("unknown argument: {unknown}")),
        }
        index += 1;
    }
    Ok(options)
}

fn json_call(method: &str, params: impl ToVariant) -> Result<Value, String> {
    let reply = ctl_call(method, &params.to_variant()).map_err(|error| error.to_string())?;
    let (json,): (String,) = reply
        .get()
        .ok_or_else(|| format!("unexpected {method} reply"))?;
    serde_json::from_str(&json).map_err(|error| format!("invalid JSON from daemon: {error}"))
}

fn bool_call(method: &str, params: impl ToVariant) -> Result<bool, String> {
    let reply = ctl_call(method, &params.to_variant()).map_err(|error| error.to_string())?;
    reply
        .get::<(bool,)>()
        .map(|(value,)| value)
        .ok_or_else(|| format!("unexpected {method} reply"))
}

fn unit_call(method: &str, params: impl ToVariant) -> Result<(), String> {
    ctl_call(method, &params.to_variant())
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn snapshot() -> Result<NotifdSnapshot, String> {
    let value = json_call("GetSnapshot", ())?;
    serde_json::from_value(value).map_err(|error| error.to_string())
}

fn ctl(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let command = args.next().ok_or("missing ctl command")?;
    match command.as_str() {
        "status" => {
            let snap = snapshot()?;
            println!(
                "{}",
                json!({
                    "dnd": snap.dnd,
                    "count": snap.notifications.len(),
                    "activePopups": snap.notifications.iter().filter(|n| n.popped_up).count()
                })
            );
        }
        "list" => {
            let snap = snapshot()?;
            println!(
                "{}",
                serde_json::to_string_pretty(&snap).map_err(|error| error.to_string())?
            );
        }
        "dnd" => {
            let enabled = match args.next().as_deref() {
                None | Some("toggle") => bool_call("ToggleDnd", ())?,
                Some("on") => {
                    unit_call("SetDnd", (true,))?;
                    true
                }
                Some("off") => {
                    unit_call("SetDnd", (false,))?;
                    false
                }
                Some(unknown) => return Err(format!("invalid dnd argument: {unknown}")),
            };
            println!("{}", json!({ "dnd": enabled }));
        }
        "dismiss" => {
            let id = args
                .next()
                .ok_or("missing notification id")?
                .parse::<u32>()
                .map_err(|_| "notification id must be a u32".to_owned())?;
            unit_call("Dismiss", (id,))?;
        }
        "clear" => unit_call("DismissAll", ())?,
        "toggle-center" => unit_call("ToggleCenter", ())?,
        "invoke" => {
            let id = args
                .next()
                .ok_or("missing notification id")?
                .parse::<u32>()
                .map_err(|_| "notification id must be a u32".to_owned())?;
            let key = args.next().ok_or("missing action key")?;
            unit_call("InvokeAction", (id, key))?;
        }
        unknown => return Err(format!("unknown ctl command: {unknown}")),
    }
    Ok(())
}

fn run_daemon(options: DaemonOptions) -> Result<ExitCode, String> {
    let loop_ = glib::MainLoop::new(None, false);
    let daemon = Daemon::new(options, loop_.clone()).map_err(|error| error.to_string())?;
    loop_.run();
    Ok(if daemon.exit_code() == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().cloned();
    match command.as_deref() {
        Some("--version") => {
            println!("astal-notifd {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some("ctl") => match ctl(args.into_iter().skip(1)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("astal-notifd ctl: {error}");
                ExitCode::FAILURE
            }
        },
        _ => match parse_options(&args) {
            Ok(options) => match run_daemon(options) {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("astal-notifd: {error}");
                    ExitCode::FAILURE
                }
            },
            Err(error) => {
                eprintln!("astal-notifd: {error}\n{USAGE}");
                ExitCode::FAILURE
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn parses_daemon_flags_and_rejects_invalid_values() {
        let options = parse_options(&args(&[
            "--default-timeout",
            "2500",
            "--max-history",
            "42",
            "--replace",
        ]))
        .unwrap();
        assert_eq!(
            options,
            DaemonOptions {
                default_timeout_ms: 2500,
                max_history: 42,
                replace: true,
            }
        );
        assert_eq!(parse_options(&[]).unwrap().default_timeout_ms, 5000);
        assert!(parse_options(&args(&["--bogus"])).is_err());
        assert!(parse_options(&args(&["--max-history", "0"])).is_err());
        assert!(parse_options(&args(&["--default-timeout", "600001"])).is_err());
        assert!(parse_options(&args(&["--default-timeout"])).is_err());
    }
}
