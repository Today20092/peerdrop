//! Running the relay in the background, from the start of the machine or of
//! the user's session: a systemd user unit, a launchd agent, or a scheduled
//! task.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::reply::{Exit, Reply, Result};

const UNIT: &str = "peerdrop-relay.service";
const LABEL: &str = "org.peerdrop.relay";
const TASK: &str = "PeerDrop Relay";

/// The systemd user unit that runs `program` on the home `home`.
pub fn unit(program: &Path, home: &Path) -> String {
    // systemd reads `%` as a specifier and `\` and `"` as escapes.
    let quote = |path: &Path| {
        let text = path.display().to_string().replace('%', "%%");
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    };
    format!(
        "[Unit]\n\
         Description=PeerDrop volunteer relay\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         ExecStart={} --home {} relay run\n\
         Restart=on-failure\n\
         RestartSec=30\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        quote(program),
        quote(home)
    )
}

/// The launchd agent that runs `program` on the home `home`.
pub fn agent(program: &Path, home: &Path) -> String {
    let text = |path: &Path| {
        let text = path.display().to_string().replace('&', "&amp;");
        text.replace('<', "&lt;").replace('>', "&gt;")
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>Label</key>\n\
         \t<string>{LABEL}</string>\n\
         \t<key>ProgramArguments</key>\n\
         \t<array>\n\
         \t\t<string>{}</string>\n\
         \t\t<string>--home</string>\n\
         \t\t<string>{}</string>\n\
         \t\t<string>relay</string>\n\
         \t\t<string>run</string>\n\
         \t</array>\n\
         \t<key>RunAtLoad</key>\n\
         \t<true/>\n\
         \t<key>KeepAlive</key>\n\
         \t<dict>\n\
         \t\t<key>SuccessfulExit</key>\n\
         \t\t<false/>\n\
         \t</dict>\n\
         \t<key>ThrottleInterval</key>\n\
         \t<integer>30</integer>\n\
         </dict>\n\
         </plist>\n",
        text(program),
        text(home)
    )
}

/// What the scheduled task runs on Windows. A path may not hold a quote there.
pub fn task(program: &Path, home: &Path) -> String {
    format!(
        "\"{}\" --home \"{}\" relay run",
        program.display(),
        home.display()
    )
}

fn user_folder(rest: &str) -> Result<PathBuf> {
    let home = std::env::home_dir()
        .ok_or_else(|| Reply::fail(Exit::Failed, "io", "this user has no home folder"))?;
    Ok(home.join(rest))
}

/// Runs a system tool and gives what it said if it failed.
fn tool(name: &str, args: &[&str]) -> Result<()> {
    let failed =
        |why: String| Reply::fail(Exit::Failed, "service_failed", format!("{name}: {why}"));
    let output = Command::new(name).args(args).output();
    let output = output.map_err(|e| failed(e.to_string()))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(failed(
        said.lines().next().unwrap_or("it failed").to_owned(),
    ))
}

/// Starts the relay now and with each start of the machine or the session.
pub fn install(program: &Path, home: &Path) -> Result<Reply> {
    let done = |how: &str, file: Option<&Path>| {
        let reply = Reply::ok(serde_json::json!({ "installed": how }));
        let reply = match file {
            Some(file) => reply.with("file", file.display().to_string()),
            None => reply,
        };
        reply
            .next("peerdrop relay status")
            .next("peerdrop relay uninstall")
    };
    match std::env::consts::OS {
        "linux" => {
            let folder = user_folder(".config/systemd/user")?;
            std::fs::create_dir_all(&folder)?;
            let file = folder.join(UNIT);
            std::fs::write(&file, unit(program, home))?;
            tool("systemctl", &["--user", "daemon-reload"])?;
            tool("systemctl", &["--user", "enable", "--now", UNIT])?;
            // Without it the unit stops when the user's last session ends.
            let lingers = tool("loginctl", &["enable-linger"]).is_ok();
            Ok(done("systemd", Some(&file)).with("starts_without_login", lingers))
        }
        "macos" => {
            let folder = user_folder("Library/LaunchAgents")?;
            std::fs::create_dir_all(&folder)?;
            let file = folder.join(format!("{LABEL}.plist"));
            std::fs::write(&file, agent(program, home))?;
            let path = file.display().to_string();
            let _ = tool("launchctl", &["unload", &path]);
            tool("launchctl", &["load", "-w", &path])?;
            Ok(done("launchd", Some(&file)).with("starts_without_login", false))
        }
        "windows" => {
            let run = task(program, home);
            let create = ["/Create", "/F", "/TN", TASK, "/SC", "ONLOGON", "/TR", &run];
            tool("schtasks", &create)?;
            tool("schtasks", &["/Run", "/TN", TASK])?;
            Ok(done("scheduled_task", None).with("starts_without_login", false))
        }
        _ => Err(Reply::fail(
            Exit::Failed,
            "service_failed",
            "this system has no service that this command knows; run `peerdrop relay run` from your own",
        )),
    }
}

/// Stops the relay and takes it out of the start of the machine.
pub fn uninstall() -> Result<Reply> {
    let done = Reply::ok(serde_json::json!({ "uninstalled": true }));
    match std::env::consts::OS {
        "linux" => {
            let file = user_folder(".config/systemd/user")?.join(UNIT);
            if !file.exists() {
                return Ok(done.with("uninstalled", false));
            }
            let _ = tool("systemctl", &["--user", "disable", "--now", UNIT]);
            std::fs::remove_file(&file)?;
            let _ = tool("systemctl", &["--user", "daemon-reload"]);
            Ok(done)
        }
        "macos" => {
            let file = user_folder("Library/LaunchAgents")?.join(format!("{LABEL}.plist"));
            if !file.exists() {
                return Ok(done.with("uninstalled", false));
            }
            let _ = tool("launchctl", &["unload", "-w", &file.display().to_string()]);
            std::fs::remove_file(&file)?;
            Ok(done)
        }
        "windows" => {
            let _ = tool("schtasks", &["/End", "/TN", TASK]);
            let gone = tool("schtasks", &["/Delete", "/F", "/TN", TASK]).is_ok();
            Ok(done.with("uninstalled", gone))
        }
        _ => Ok(done.with("uninstalled", false)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_runs_the_relay_of_one_home() {
        let unit = unit(
            Path::new("/opt/my apps/peerdrop"),
            Path::new("/home/a/100%.peerdrop"),
        );
        assert!(unit.contains(
            "ExecStart=\"/opt/my apps/peerdrop\" --home \"/home/a/100%%.peerdrop\" relay run\n"
        ));
        assert!(unit.contains("Restart=on-failure") && unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn an_agent_keeps_the_relay_running() {
        let agent = agent(
            Path::new("/Applications/a&b/peerdrop"),
            Path::new("/Users/a/.peerdrop"),
        );
        assert!(agent.contains("<string>/Applications/a&amp;b/peerdrop</string>"));
        assert!(agent.contains("<string>/Users/a/.peerdrop</string>"));
        assert!(agent.contains("<key>RunAtLoad</key>") && agent.contains(LABEL));
        let run = agent.find("<string>relay</string>").unwrap();
        assert!(agent[run..].contains("<string>run</string>"));
    }

    #[test]
    fn a_task_quotes_its_paths() {
        let task = task(
            Path::new(r"C:\Program Files\peerdrop.exe"),
            Path::new(r"C:\Users\a\.peerdrop"),
        );
        assert_eq!(
            task,
            r#""C:\Program Files\peerdrop.exe" --home "C:\Users\a\.peerdrop" relay run"#
        );
    }
}
