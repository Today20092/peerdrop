//! Per-user background jobs for the relay and the receiver.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::reply::{APPROVAL, Exit, Reply, Result};

mod windows;

/// A user service manager can request a clean stop without a terminal.
pub(crate) fn asked_to_stop() -> impl Future<Output = ()> {
    let interrupt = tokio::signal::ctrl_c();
    // Register SIGTERM before announcing readiness, even before the first poll.
    #[cfg(unix)]
    let term = {
        use tokio::signal::unix::{SignalKind, signal};
        signal(SignalKind::terminate())
    };
    async move {
        #[cfg(unix)]
        if let Ok(mut term) = term {
            tokio::select! {
                _ = interrupt => {}
                _ = term.recv() => {}
            }
            return;
        }
        let _ = interrupt.await;
    }
}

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
            Self::Serve => "serve --no-events",
        }
    }

    fn unit_name(self) -> String {
        format!("peerdrop-{}.service", self.name())
    }

    fn label(self) -> String {
        format!("org.peerdrop.{}", self.name())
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
            let text = path.display().to_string().replace('%', "%%");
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
            // systemd expands variables in arguments, but resolves the executable literally.
            quote(home).replace('$', "$$"),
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
    fn installed(self, how: &str, file: Option<&Path>, lingers: bool) -> Reply {
        let mut reply = Reply::ok(serde_json::json!({
            "installed": how, "starts_without_login": lingers
        }));
        if let Some(file) = file {
            reply = reply.with("file", file.display().to_string());
        }
        self.after_install(reply)
    }

    fn after_install(self, reply: Reply) -> Reply {
        let name = self.name();
        reply
            .next(format!("peerdrop {name} status"))
            .next_with(format!("peerdrop {name} uninstall"), &[APPROVAL])
    }

    /// Registers and starts this job only on an explicit install request.
    pub(crate) fn install(self, program: &Path, home: &Path) -> Result<Reply> {
        if !valid_path(program) || !valid_path(home) {
            return Err(Reply::fail(
                Exit::Failed,
                "service_failed",
                "the service needs absolute paths that can be written as a single line of text",
            ));
        }
        // The registration can outlive a failed start, so the reply says how to remove it.
        let tool = |name, args: &[&str]| tool(name, args).map_err(|e| self.after_install(e));
        match std::env::consts::OS {
            "linux" => {
                // systemd rejects these in the executable even inside a quoted string.
                if program.to_string_lossy().contains(['\\', '\'', '"']) {
                    return Err(Reply::fail(
                        Exit::Failed,
                        "service_failed",
                        "systemd requires a program path without quotes or backslashes",
                    ));
                }
                let folder = user_folder(".config/systemd/user")?;
                std::fs::create_dir_all(&folder)?;
                let unit = self.unit_name();
                let file = folder.join(&unit);
                std::fs::write(&file, self.unit(program, home))?;
                tool("systemctl", &["--user", "daemon-reload"])?;
                if matches!(self, Self::Serve) {
                    // An already active unit can still be serving the old home.
                    tool("systemctl", &["--user", "enable", &unit])?;
                    tool("systemctl", &["--user", "restart", &unit])?;
                } else {
                    tool("systemctl", &["--user", "enable", "--now", &unit])?;
                }
                // Without it the unit stops when the user's last session ends.
                let lingers =
                    matches!(self, Self::Relay) && tool("loginctl", &["enable-linger"]).is_ok();
                Ok(self.installed("systemd", Some(&file), lingers))
            }
            "macos" => {
                let folder = user_folder("Library/LaunchAgents")?;
                std::fs::create_dir_all(&folder)?;
                let file = folder.join(format!("{}.plist", self.label()));
                std::fs::write(&file, self.agent(program, home))?;
                let path = file.display().to_string();
                let _ = tool("launchctl", &["unload", &path]);
                tool("launchctl", &["load", "-w", &path])?;
                Ok(self.installed("launchd", Some(&file), false))
            }
            "windows" => {
                windows::install(self, program, home)?;
                Ok(self.installed("scheduled_task", None, false))
            }
            _ => Err(Reply::fail(
                Exit::Failed,
                "service_failed",
                "this system has no supported service manager. Start PeerDrop yourself",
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
                let stopped = tool("systemctl", &["--user", "disable", "--now", &unit]);
                if matches!(self, Self::Serve) {
                    stopped?;
                }
                std::fs::remove_file(&file)?;
                // The job is already disabled, stopped and removed.
                let _ = tool("systemctl", &["--user", "daemon-reload"]);
                Ok(done)
            }
            "macos" => {
                let file =
                    user_folder("Library/LaunchAgents")?.join(format!("{}.plist", self.label()));
                if !file.exists() {
                    return Ok(done.with("uninstalled", false));
                }
                let stopped = tool("launchctl", &["unload", "-w", &file.display().to_string()]);
                if matches!(self, Self::Serve) {
                    stopped?;
                }
                std::fs::remove_file(&file)?;
                Ok(done)
            }
            "windows" => Ok(done.with("uninstalled", windows::uninstall(self)?)),
            _ => Ok(done.with("uninstalled", false)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_can_check_status_but_must_not_undo_itself() {
        for service in [Service::Serve, Service::Relay] {
            let reply = service.installed("scheduled_task", None, false);
            let steps = reply.get("next_steps").unwrap();
            assert_eq!(steps[0]["args"][2], "status");
            assert_eq!(steps[0]["ready"], true);
            assert_eq!(steps[1]["args"][2], "uninstall");
            assert_eq!(steps[1]["ready"], false);
            assert_eq!(steps[1]["needs"], serde_json::json!(["approval"]));
        }
    }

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
            Path::new("/opt/my $apps/%h/peerdrop"),
            Path::new(r#"/home/a/100% "$HOME"\data"#),
        );
        assert!(unit.lines().any(|line| line ==
            r#"ExecStart="/opt/my $apps/%%h/peerdrop" --home "/home/a/100%% \"$$HOME\"\\data" serve --no-events"#));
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
            \t\t<string>--no-events</string>\n\
            \t</array>"
        ));
        assert!(agent.contains("<key>StandardOutPath</key>\n\t<string>/dev/null</string>"));
        assert!(agent.contains("<key>StandardErrorPath</key>\n\t<string>/dev/null</string>"));
    }
}
