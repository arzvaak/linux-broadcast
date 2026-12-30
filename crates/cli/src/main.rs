use anyhow::{Context, Result, bail};
use broadcast_protocol::{Request, Status, defaults, request};
fn call(req: Request) -> Result<Status> {
    request(req).map_err(anyhow::Error::msg)
}
fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_else(|| "status".into());
    let request = match cmd.as_str() {
        "status" => Request::Status,
        "quit" => Request::Quit,
        "stop" => Request::Stop,
        "start" | "set" => {
            let current = call(Request::Status)?;
            let mut s = current.settings;
            let mut flags = Vec::new();
            while let Some(key) = args.next() {
                flags.push((key, args.next().context("Missing option value")?));
            }
            for (key, val) in &flags {
                if key == "--effect" {
                    let t = current
                        .tunings
                        .get(val)
                        .cloned()
                        .unwrap_or_else(|| defaults(val));
                    s.effect = val.clone();
                    s.frame_ms = t.frame_ms;
                    s.vad = t.vad;
                    s.intensity = t.intensity;
                }
            }
            for (key, val) in flags {
                match key.as_str() {
                    "--effect" => {}
                    "--input" => s.input = val,
                    "--output" => s.output = val,
                    "--monitor" => s.monitor = val.parse()?,
                    "--make-default" => s.make_default = val.parse()?,
                    "--vad" => s.vad = val.parse()?,
                    "--intensity" => s.intensity = val.parse()?,
                    "--frame-ms" => s.frame_ms = val.parse()?,
                    "--policy" => {
                        s.policy = match val.as_str() {
                            "balanced" => 0,
                            "low" => 1,
                            "always" => 2,
                            _ => bail!("Use balanced, low or always"),
                        }
                    }
                    _ => bail!("Unknown option {key}"),
                }
            }
            if cmd == "start" {
                Request::Start(s)
            } else {
                Request::Configure(s)
            }
        }
        "help" | "--help" | "-h" => {
            println!(
                "linux-broadcastctl status | stop | quit | start | set\nstart/set accept --input NAME --effect ID --intensity 0..1 --frame-ms 10|20 --vad true|false --policy balanced|low|always --output NAME --monitor true|false --make-default true|false"
            );
            return Ok(());
        }
        _ => bail!("Unknown command. See --help"),
    };
    println!("{}", serde_json::to_string_pretty(&call(request)?)?);
    Ok(())
}
