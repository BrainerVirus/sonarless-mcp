//! The gateway (`sonarless-mcp serve`) must be up before a direct client without a
//! pre-connect hook connects, so setup starts it at login: a systemd user unit on
//! Linux, a LaunchAgent on macOS, and on Windows a per-user Run key (no admin) that
//! starts a tiny VBScript through wscript, a GUI program, which runs the console
//! binary with a hidden window: no console flashes at login. Windows has no service
//! manager, so there the gateway restarts itself after an update (detached, no
//! window).
use super::{Env, at};
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

const UNIT_NAME: &str = "sonarless-mcp-gateway.service";
const LAUNCH_LABEL: &str = "io.github.brainervirus.sonarless-mcp.gateway";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "SonarlessMcpGateway";
/// Tells the gateway a service manager restarts it, so on a self-update it just
/// exits instead of spawning its replacement.
pub const SUPERVISED_ENV: &str = "SONARLESS_GATEWAY_SUPERVISED";

/// Whether this OS has a login autostart setup can manage.
pub fn supported(e: &Env) -> bool {
    match e.goos {
        "linux" => e.has("systemctl"),
        "darwin" => e.has("launchctl"),
        "windows" => e.has("reg") && e.has("wscript"),
        _ => false,
    }
}

/// The unit, LaunchAgent or launcher file; none where unsupported.
pub fn file(e: &Env) -> Option<PathBuf> {
    match e.goos {
        "linux" => Some(at(&e.app_data(), &format!("systemd/user/{UNIT_NAME}"))),
        "darwin" => Some(at(&e.home, &format!("Library/LaunchAgents/{LAUNCH_LABEL}.plist"))),
        "windows" => Some(at(&e.app_data(), "sonarless-mcp/gateway-autostart.vbs")),
        _ => None,
    }
}

/// The autostart entry setup installed, if there is one.
pub fn installed(e: &Env) -> Option<PathBuf> {
    file(e).filter(|f| f.metadata().is_ok_and(|m| !m.is_dir()))
}

#[cfg(unix)]
fn launchd_domain() -> String {
    format!("gui/{}", rustix::process::getuid().as_raw())
}

#[cfg(not(unix))]
fn launchd_domain() -> String {
    "gui/-1".into()
}

/// Writes the autostart entry for `exe serve` and starts (or restarts) the gateway
/// through it. `env` is passed to the gateway (e.g. SONARLESS_HOME), so it reads
/// the same config as the clients.
pub fn install(e: &Env, exe: &str, log_file: &Path, env: &BTreeMap<String, String>) -> Result<PathBuf> {
    let Some(file) = file(e).filter(|_| supported(e)) else {
        bail!("no login autostart on {}", e.goos);
    };
    let mut supervised = env.clone();
    supervised.entry(SUPERVISED_ENV.into()).or_insert_with(|| "1".into());
    let body = match e.goos {
        "windows" => vbs_launcher(exe, env),
        "darwin" => launch_agent(exe, &log_file.to_string_lossy(), &supervised),
        _ => systemd_unit(exe, &supervised),
    };
    super::write_private_file(&file, &body)?;
    if let Err(err) = start(e, &file) {
        let _ = fs::remove_file(&file); // half-installed is worse than none: callers fall back to the shim
        return Err(err);
    }
    Ok(file)
}

fn start(e: &Env, file: &Path) -> Result<()> {
    let path = file.to_string_lossy();
    match e.goos {
        "windows" => {
            let launch = format!("wscript.exe \"{path}\"");
            let add = ["add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &launch, "/f"];
            (e.run)("reg", &add)?;
            (e.run)("wscript", &[&path])?; // start it now; returns at once
        }
        "darwin" => {
            let domain = launchd_domain();
            let _ = (e.run)("launchctl", &["bootout", &format!("{domain}/{LAUNCH_LABEL}")]);
            (e.run)("launchctl", &["bootstrap", &domain, &path])?;
        }
        _ => {
            (e.run)("systemctl", &["--user", "daemon-reload"])?;
            (e.run)("systemctl", &["--user", "enable", UNIT_NAME])?;
            // restart, not start: a running gateway may be an older binary.
            (e.run)("systemctl", &["--user", "restart", UNIT_NAME])?;
        }
    }
    Ok(())
}

/// Stops the gateway service and deletes its entry.
pub fn remove(e: &Env) -> Result<()> {
    let Some(file) = installed(e) else { return Ok(()) };
    let _ = match e.goos {
        "windows" => (e.run)("reg", &["delete", RUN_KEY, "/v", RUN_VALUE, "/f"]),
        "darwin" => (e.run)(
            "launchctl",
            &["bootout", &format!("{}/{LAUNCH_LABEL}", launchd_domain())],
        ),
        _ => (e.run)("systemctl", &["--user", "disable", "--now", UNIT_NAME]),
    };
    fs::remove_file(&file).map_err(|err| super::io_error("remove", &file, &err))?;
    if e.goos == "linux" {
        let _ = (e.run)("systemctl", &["--user", "daemon-reload"]);
    }
    Ok(())
}

/// Quotes a word for ExecStart/Environment lines.
fn systemd_quote(s: &str) -> String {
    let escaped = s.replace('\\', r"\\").replace('"', "\\\"").replace('%', "%%");
    format!("\"{escaped}\"")
}

fn systemd_unit(exe: &str, env: &BTreeMap<String, String>) -> String {
    let mut b = format!(
        "# Written by `sonarless-mcp setup`; `sonarless-mcp setup --remove` deletes it.\n\
         [Unit]\nDescription=sonarless-mcp gateway (one MCP endpoint for every AI client)\n\n\
         [Service]\nExecStart={} serve\n",
        systemd_quote(exe)
    );
    for (k, v) in env {
        let _ = writeln!(b, "Environment={}", systemd_quote(&format!("{k}={v}")));
    }
    // KillMode=process: a restart must not take down the idle watcher the
    // gateway spawned (it outlives the gateway by design).
    b + "Restart=always\nRestartSec=2\nKillMode=process\n\n[Install]\nWantedBy=default.target\n"
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn launch_agent(exe: &str, log_file: &str, env: &BTreeMap<String, String>) -> String {
    let (exe, log) = (xml_escape(exe), xml_escape(log_file));
    let mut b = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LAUNCH_LABEL}</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>serve</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
  <key>EnvironmentVariables</key><dict>
"#
    );
    for (k, v) in env {
        let _ = writeln!(b, "    <key>{}</key><string>{}</string>", xml_escape(k), xml_escape(v));
    }
    b + "  </dict>\n</dict>\n</plist>\n"
}

/// Starts `exe serve` with no window (Run style 0, don't wait).
fn vbs_launcher(exe: &str, env: &BTreeMap<String, String>) -> String {
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let mut b = String::from(
        "' Written by `sonarless-mcp setup`; `sonarless-mcp setup --remove` deletes it.\r\n\
         Set sh = CreateObject(\"WScript.Shell\")\r\nSet env = sh.Environment(\"Process\")\r\n",
    );
    for (k, v) in env {
        let _ = write!(b, "env({}) = {}\r\n", quote(k), quote(v));
    }
    b + &format!("sh.Run {}, 0, False\r\n", quote(&format!("\"{exe}\" serve")))
}

#[cfg(test)]
mod tests {
    use super::super::tests::Home;
    use super::*;

    fn env(name: &str, value: &str) -> BTreeMap<String, String> {
        [(name.to_owned(), value.to_owned())].into()
    }

    #[test]
    fn a_unit_is_written_privately_with_its_environment_quoted_and_removed() {
        let h = Home::new("linux");
        let unit = install(
            &h.env,
            "/opt/bin/sonarless-mcp",
            Path::new(""),
            &env("SONARLESS_HOME", "/x y%"),
        )
        .unwrap();
        let want = "# Written by `sonarless-mcp setup`; `sonarless-mcp setup --remove` deletes it.
[Unit]
Description=sonarless-mcp gateway (one MCP endpoint for every AI client)

[Service]
ExecStart=\"/opt/bin/sonarless-mcp\" serve
Environment=\"SONARLESS_GATEWAY_SUPERVISED=1\"
Environment=\"SONARLESS_HOME=/x y%%\"
Restart=always
RestartSec=2
KillMode=process

[Install]
WantedBy=default.target
";
        assert_eq!(fs::read_to_string(&unit).unwrap(), want);
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&unit.metadata().unwrap().permissions()) & 0o777,
            0o600,
            "it can carry SONARLESS_ADMIN_PASS"
        );
        remove(&h.env).unwrap();
        assert!(installed(&h.env).is_none());
        let ran = h.calls().join("\n");
        for want in [
            "systemctl --user enable sonarless-mcp-gateway.service",
            "systemctl --user restart sonarless-mcp-gateway.service",
            "systemctl --user disable --now sonarless-mcp-gateway.service",
        ] {
            assert!(ran.contains(want), "{want} not in {ran}");
        }
    }

    #[test]
    fn a_unit_an_earlier_setup_wrote_is_replaced_not_duplicated() {
        let h = Home::new("linux");
        let unit = file(&h.env).unwrap();
        fs::create_dir_all(unit.parent().unwrap()).unwrap();
        fs::write(&unit, "# Written by `sonarless-mcp setup`\nExecStart=\"/old\" serve\n").unwrap();
        assert_eq!(installed(&h.env).as_ref(), Some(&unit));
        assert_eq!(install(&h.env, "/new", Path::new(""), &BTreeMap::new()).unwrap(), unit);
        assert!(!fs::read_to_string(&unit).unwrap().contains("/old"));
        assert_eq!(fs::read_dir(unit.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn windows_gets_a_run_key_and_a_hidden_launcher() {
        let h = Home::new("windows");
        let exe = r"C:\Program Files\sonarless-mcp\sonarless-mcp.exe";
        let vbs = install(&h.env, exe, Path::new(""), &env("SONARLESS_HOME", "C:\\s \"x\"")).unwrap();
        let text = fs::read_to_string(&vbs).unwrap();
        assert!(
            text.contains(r#"sh.Run """C:\Program Files\sonarless-mcp\sonarless-mcp.exe"" serve", 0, False"#),
            "{text}"
        );
        assert!(text.contains(r#"env("SONARLESS_HOME") = "C:\s ""x""""#), "{text}");
        assert!(
            !text.contains(SUPERVISED_ENV),
            "no service manager restarts it on Windows: it must respawn itself after an update"
        );
        remove(&h.env).unwrap();
        let path = vbs.display();
        assert_eq!(
            h.calls(),
            [
                format!("reg add {RUN_KEY} /v {RUN_VALUE} /t REG_SZ /d wscript.exe \"{path}\" /f"),
                format!("wscript {path}"),
                format!("reg delete {RUN_KEY} /v {RUN_VALUE} /f"),
            ]
        );
    }

    #[test]
    fn a_launch_agent_escapes_xml() {
        let text = launch_agent("/a&b", "/l", &env("K", "<v>"));
        assert!(text.contains("<string>/a&amp;b</string><string>serve</string>"));
        assert!(text.ends_with("<dict>\n    <key>K</key><string>&lt;v&gt;</string>\n  </dict>\n</dict>\n</plist>\n"));
    }
}
