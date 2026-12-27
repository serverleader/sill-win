use panespan_core::origin::{classify, Origin};
use std::net::IpAddr;
use std::process::Command;

pub const PORT: u16 = 7455;

pub fn parse(output: &str) -> Vec<IpAddr> {
    output
        .lines()
        .filter_map(|l| l.trim().parse::<IpAddr>().ok())
        .filter(|ip| classify(*ip) == Origin::Tailnet)
        .collect()
}

pub fn addresses() -> Result<Vec<IpAddr>, String> {
    let candidates: &[&str] = if cfg!(windows) {
        &[r"C:\Program Files\Tailscale\tailscale.exe", "tailscale"]
    } else {
        &["tailscale"]
    };
    let mut last = String::from("not found");
    for exe in candidates {
        match Command::new(exe).arg("ip").output() {
            Ok(out) if out.status.success() => {
                let ips = parse(&String::from_utf8_lossy(&out.stdout));
                return if ips.is_empty() {
                    Err("Tailscale reports no tailnet address".into())
                } else {
                    Ok(ips)
                };
            }
            Ok(out) => last = String::from_utf8_lossy(&out.stderr).trim().to_string(),
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("could not read the Tailscale address: {last}"))
}
