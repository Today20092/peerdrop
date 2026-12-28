//! Per-user background jobs for the relay and the receiver.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::reply::{Exit, Reply, Result};

#[derive(Clone, Copy)]
pub(crate) enum Service {
    Relay,
    Serve,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::Relay => "relay",
            Self::Serve => "serve",
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::Relay => "relay run",
            Self::Serve => "serve",
        }
    }

    fn unit_name(self) -> String {
        format!("peerdrop-{}.service", self.name())
    }

    fn label(self) -> String {
        format!("org.peerdrop.{}", self.name())
    }

    fn task_name(self) -> &'static str {
        match self {
            Self::Relay => "PeerDrop Relay",
            Self::Serve => "PeerDrop Serve",
        }
    }

    /// The systemd user unit that runs `program` on the home `home`.
    fn unit(self, program: &Path, home: &Path) -> String {
        // A relay may have enabled lingering, so default.target can start before login.
        let (description, session, output, target) = match self {
            Self::Relay => ("volunteer relay", "", "", "default.target"),
            Self::Serve => (
                "receiver",
                "PartOf=graphical-session.target\n",
                "StandardOutput=null\nStandardError=null\n",
                "graphical-session.target",
            ),
        };
        let quote = |path: &Path| {
            let text = path
                .display()
                .to_string()
                .replace('%', "%%")
                .replace('$', "$$");
            format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
        };
        format!(
            "[Unit]\n\
             Description=PeerDrop {description}\n\
             {session}\
             After=network-online.target\n\
             Wants=network-online.target\n\
             \n\
             [Service]\n\
             ExecStart={} --home {} {}\n\
             {output}\
             Restart=on-failure\n\
             RestartSec=30\n\
             \n\
             [Install]\n\
             WantedBy={target}\n",
            quote(program),
            quote(home),
            self.command()
        )
    }

    /// The launchd agent that runs `program` on the home `home`.
    fn agent(self, program: &Path, home: &Path) -> String {
        let command: String = self
            .command()
            .split_ascii_whitespace()
            .map(|word| format!("\t\t<string>{word}</string>\n"))
            .collect();
        let output = match self {
            Self::Relay => "",
            Self::Serve => {
                "\t<key>StandardOutPath</key>\n\t<string>/dev/null</string>\n\
                        \t<key>StandardErrorPath</key>\n\t<string>/dev/null</string>\n"
            }
        };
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
             \t<string>{}</string>\n\
             \t<key>ProgramArguments</key>\n\
             \t<array>\n\
             \t\t<string>{}</string>\n\
             \t\t<string>--home</string>\n\
             \t\t<string>{}</string>\n\
             {command}\
             \t</array>\n\
             {output}\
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
            self.label(),
            text(program),
            text(home)
        )
    }

    /// What the scheduled task runs on Windows. A path may not hold a quote there.
    fn task(self, program: &Path, home: &Path) -> String {
        // Double trailing backslashes before a closing Windows argument quote.
        let home = home.display().to_string();
        let trailing = &home[home.trim_end_matches('\\').len()..];
        format!(
            "\"{}\" --home \"{home}{trailing}\" {}",
            program.display(),
            self.command()
        )
    }

    fn task_args(self, run: &str) -> Vec<&str> {
        let mut args = vec![
            "/Create",
            "/F",
            "/TN",
            self.task_name(),
            "/SC",
            "ONLOGON",
            "/TR",
            run,
        ];
        if matches!(self, Self::Serve) {
            args.extend(["/IT", "/RL", "LIMITED"]);
        }
        args
    }
}

fn valid_path(path: &Path) -> bool {
    path.is_absolute()
        && path.to_str().is_some_and(|text| {
            !(text.contains(char::is_control) || (cfg!(windows) && text.contains('"')))
        })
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

impl Service {
    /// Registers and starts this job only on an explicit install request.
    pub(crate) fn install(self, program: &Path, home: &Path) -> Result<Reply> {
        if !valid_path(program) || !valid_path(home) {
            return Err(Reply::fail(
                Exit::Failed,
                "service_failed",
                "the service needs absolute paths that can be written as a single line of text",
            ));
        }
        let name = self.name();
        let done = |how: &str, file: Option<&Path>| {
            let reply = Reply::ok(serde_json::json!({ "installed": how }));
            let reply = match file {
                Some(file) => reply.with("file", file.display().to_string()),
                None => reply,
            };
            reply
                .next(format!("peerdrop {name} status"))
                .next(format!("peerdrop {name} uninstall"))
        };
        match std::env::consts::OS {
            "linux" => {
                let folder = user_folder(".config/systemd/user")?;
                std::fs::create_dir_all(&folder)?;
                let unit = self.unit_name();
                let file = folder.join(&unit);
                std::fs::write(&file, self.unit(program, home))?;
                tool("systemctl", &["--user", "daemon-reload"])?;
                tool("systemctl", &["--user", "enable", "--now", &unit])?;
                // Without it the unit stops when the user's last session ends.
                let lingers =
                    matches!(self, Self::Relay) && tool("loginctl", &["enable-linger"]).is_ok();
                Ok(done("systemd", Some(&file)).with("starts_without_login", lingers))
            }
            "macos" => {
                let folder = user_folder("Library/LaunchAgents")?;
                std::fs::create_dir_all(&folder)?;
                let file = folder.join(format!("{}.plist", self.label()));
                std::fs::write(&file, self.agent(program, home))?;
                let path = file.display().to_string();
                let _ = tool("launchctl", &["unload", &path]);
                tool("launchctl", &["load", "-w", &path])?;
                Ok(done("launchd", Some(&file)).with("starts_without_login", false))
            }
            "windows" => {
                let run = self.task(program, home);
                tool("schtasks", &self.task_args(&run))?;
                tool("schtasks", &["/Run", "/TN", self.task_name()])?;
                Ok(done("scheduled_task", None).with("starts_without_login", false))
            }
            _ => Err(Reply::fail(
                Exit::Failed,
                "service_failed",
                format!(
                    "this system has no service that this command knows; run `peerdrop {}` from your own",
                    self.command()
                ),
            )),
        }
    }

    /// Stops and removes just this job.
    pub(crate) fn uninstall(self) -> Result<Reply> {
        let done = Reply::ok(serde_json::json!({ "uninstalled": true }));
        match std::env::consts::OS {
            "linux" => {
                let unit = self.unit_name();
                let file = user_folder(".config/systemd/user")?.join(&unit);
                if !file.exists() {
                    return Ok(done.with("uninstalled", false));
                }
                let _ = tool("systemctl", &["--user", "disable", "--now", &unit]);
                std::fs::remove_file(&file)?;
                let _ = tool("systemctl", &["--user", "daemon-reload"]);
                Ok(done)
            }
            "macos" => {
                let file =
                    user_folder("Library/LaunchAgents")?.join(format!("{}.plist", self.label()));
                if !file.exists() {
                    return Ok(done.with("uninstalled", false));
                }
                let _ = tool("launchctl", &["unload", "-w", &file.display().to_string()]);
                std::fs::remove_file(&file)?;
                Ok(done)
            }
            "windows" => {
                let task = self.task_name();
                let _ = tool("schtasks", &["/End", "/TN", task]);
                let gone = tool("schtasks", &["/Delete", "/F", "/TN", task]).is_ok();
                Ok(done.with("uninstalled", gone))
            }
            _ => Ok(done.with("uninstalled", false)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_paths_must_be_absolute_and_cannot_add_directives() {
        let root = if cfg!(windows) {
            Path::new(r"C:\")
        } else {
            Path::new("/")
        };
        assert!(valid_path(&root.join("my home")));
        assert!(!valid_path(Path::new("relative")));
        assert!(!valid_path(&root.join("my home\nRestart=always")));
        assert_eq!(valid_path(&root.join("a\"b")), !cfg!(windows));
    }

    #[test]
    fn a_unit_runs_the_relay_of_one_home() {
        assert_eq!(Service::Relay.unit_name(), "peerdrop-relay.service");
        let unit = Service::Relay.unit(
            Path::new("/opt/my apps/peerdrop"),
            Path::new("/home/a/100%.peerdrop"),
        );
        assert!(unit.contains(
            "ExecStart=\"/opt/my apps/peerdrop\" --home \"/home/a/100%%.peerdrop\" relay run\n"
        ));
        assert!(unit.contains("Restart=on-failure") && unit.contains("WantedBy=default.target"));
        assert!(!unit.contains("StandardOutput"));
    }

    #[test]
    fn the_receiver_unit_only_starts_at_login_and_discards_events() {
        assert_eq!(Service::Serve.unit_name(), "peerdrop-serve.service");
        let unit = Service::Serve.unit(
            Path::new("/opt/my apps/peerdrop"),
            Path::new(r#"/home/a/100% "$HOME"\data"#),
        );
        assert!(unit.lines().any(|line| line ==
            r#"ExecStart="/opt/my apps/peerdrop" --home "/home/a/100%% \"$$HOME\"\\data" serve"#));
        assert!(unit.contains("StandardOutput=null\nStandardError=null\n"));
        assert!(unit.contains("PartOf=graphical-session.target\n"));
        assert!(unit.contains("WantedBy=graphical-session.target\n"));
        assert!(!unit.contains("default.target"));
    }

    #[test]
    fn an_agent_keeps_the_relay_running() {
        let agent = Service::Relay.agent(
            Path::new("/Applications/a&b/peerdrop"),
            Path::new("/Users/a/.peerdrop"),
        );
        assert!(agent.contains("<string>/Applications/a&amp;b/peerdrop</string>"));
        assert!(agent.contains("<string>/Users/a/.peerdrop</string>"));
        assert!(agent.contains("<key>RunAtLoad</key>") && agent.contains("org.peerdrop.relay"));
        let run = agent.find("<string>relay</string>").unwrap();
        assert!(agent[run..].contains("<string>run</string>"));
        assert!(!agent.contains("StandardOutPath"));
    }

    #[test]
    fn the_receiver_agent_has_only_the_home_and_discards_events() {
        let agent = Service::Serve.agent(
            Path::new("/Applications/a&b/peerdrop"),
            Path::new("/Users/a/one <home>"),
        );
        assert!(agent.contains("<string>org.peerdrop.serve</string>"));
        assert!(agent.contains(
            "\t<array>\n\
            \t\t<string>/Applications/a&amp;b/peerdrop</string>\n\
            \t\t<string>--home</string>\n\
            \t\t<string>/Users/a/one &lt;home&gt;</string>\n\
            \t\t<string>serve</string>\n\
            \t</array>"
        ));
        assert!(agent.contains("<key>StandardOutPath</key>\n\t<string>/dev/null</string>"));
        assert!(agent.contains("<key>StandardErrorPath</key>\n\t<string>/dev/null</string>"));
    }

    #[test]
    fn a_task_quotes_its_paths() {
        assert_eq!(Service::Relay.task_name(), "PeerDrop Relay");
        let task = Service::Relay.task(
            Path::new(r"C:\Program Files\peerdrop.exe"),
            Path::new(r"C:\Users\a\.peerdrop"),
        );
        assert_eq!(
            task,
            r#""C:\Program Files\peerdrop.exe" --home "C:\Users\a\.peerdrop" relay run"#
        );
    }

    #[test]
    fn the_receiver_task_requires_a_logged_in_user() {
        let run = Service::Serve.task(
            Path::new(r"C:\Program Files\peerdrop.exe"),
            Path::new(r"C:\my home\"),
        );
        assert_eq!(
            run,
            r#""C:\Program Files\peerdrop.exe" --home "C:\my home\\" serve"#
        );
        assert_eq!(
            Service::Serve.task_args(&run),
            [
                "/Create",
                "/F",
                "/TN",
                "PeerDrop Serve",
                "/SC",
                "ONLOGON",
                "/TR",
                &run,
                "/IT",
                "/RL",
                "LIMITED"
            ]
        );
    }
}
