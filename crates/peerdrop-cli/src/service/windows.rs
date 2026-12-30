//! Per-user Windows scheduled tasks.

use std::path::Path;
use std::process::Command;

use super::{Exit, Reply, Result, Service, tool};

const RELAY: &str = "PeerDrop Relay";

/// The script puts the user's identifier in place of `current`.
fn task_name(service: Service) -> &'static str {
    match service {
        Service::Relay => RELAY,
        Service::Serve => "PeerDrop Serve current",
    }
}

fn relay_command(program: &Path, home: &Path) -> String {
    format!(
        "\"{}\" {}",
        program.display(),
        arguments(Service::Relay, home)
    )
}

fn arguments(service: Service, home: &Path) -> String {
    // Double trailing backslashes before a closing Windows argument quote.
    let home = home.display().to_string();
    let trailing = &home[home.trim_end_matches('\\').len()..];
    format!("--home \"{home}{trailing}\" {}", service.command())
}

pub(super) fn install(service: Service, program: &Path, home: &Path) -> Result<()> {
    match service {
        Service::Relay => {
            let run = relay_command(program, home);
            tool(
                "schtasks",
                &["/Create", "/F", "/TN", RELAY, "/SC", "ONLOGON", "/TR", &run],
            )?;
            tool("schtasks", &["/Run", "/TN", RELAY]).map_err(|e| service.after_install(e))
        }
        Service::Serve => {
            scheduled(service, Some(receiver_xml(program, home)?))?;
            Ok(())
        }
    }
}

pub(super) fn uninstall(service: Service) -> Result<bool> {
    match service {
        Service::Relay => Ok(scheduled(service, None).unwrap_or(false)),
        Service::Serve => scheduled(service, None),
    }
}

fn receiver_xml(program: &Path, home: &Path) -> Result<String> {
    // Task Scheduler expands environment variables in both Exec fields.
    for path in [program, home] {
        if path.display().to_string().matches('%').count() > 1 {
            return Err(Reply::fail(
                Exit::Failed,
                "service_failed",
                "the scheduled receiver cannot use paths with multiple percent signs",
            ));
        }
    }
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let command = escape(&program.display().to_string());
    let args = escape(&arguments(Service::Serve, home));
    Ok(format!(
        r#"<Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger>
      <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
      <UserId>current</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Receiver">
      <UserId>current</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure><Interval>PT1M</Interval><Count>255</Count></RestartOnFailure>
  </Settings>
  <Actions Context="Receiver">
    <Exec><Command>{command}</Command><Arguments>{args}</Arguments></Exec>
  </Actions>
</Task>"#
    ))
}

// Pass XML as Unicode data, never as PowerShell source or a temporary file.
const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$name = $env:PEERDROP_TASK_NAME.Replace('current', $sid)
$scheduler = New-Object -ComObject Schedule.Service
$scheduler.Connect()
$folder = $scheduler.GetFolder('\')
if ($env:PEERDROP_TASK_XML) {
    $xml = $env:PEERDROP_TASK_XML.Replace('<UserId>current</UserId>', "<UserId>$sid</UserId>")
    # TASK_CREATE, TASK_LOGON_INTERACTIVE_TOKEN. An existing job may use another home.
    $task = $folder.RegisterTask($name, $xml, 2, $sid, $null, 3)
    $null = $task.Run($null)
} else {
    try { $task = $folder.GetTask($name) } catch {
        if ($_.Exception.GetBaseException().HResult -eq 0x80070002) { exit 44 }
        throw
    }
    $running = @($task.GetInstances(0) | ForEach-Object { $_.EnginePID })
    try { $task.Stop(0) } catch {
        # SCHED_E_TASK_NOT_RUNNING
        if ($_.Exception.GetBaseException().HResult -ne 0x8004130B) { throw }
    }
    # Stop returns about a second before the process ends, and a new start refuses until then.
    if ($running) { Wait-Process -Id $running -Timeout 15 -ErrorAction Ignore }
    $folder.DeleteTask($name, 0)
}
"#;

/// Registers and starts the receiver's task from `xml`, or stops and removes the task of `service`.
fn scheduled(service: Service, xml: Option<String>) -> Result<bool> {
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]);
    command.env("PEERDROP_TASK_NAME", task_name(service));
    if let Some(xml) = &xml {
        command.env("PEERDROP_TASK_XML", xml);
    } else {
        command.env_remove("PEERDROP_TASK_XML");
    }
    let output = command.output().map_err(|_| {
        Reply::fail(
            Exit::Failed,
            "service_failed",
            "could not start Windows PowerShell to manage the receiver task",
        )
    })?;
    receiver_result(output.status.code(), xml.is_some())
}

fn receiver_result(code: Option<i32>, installing: bool) -> Result<bool> {
    match code {
        Some(0) => Ok(true),
        Some(44) if !installing => Ok(false),
        _ if installing => Err(Service::Serve.after_install(Reply::fail(
            Exit::Failed,
            "service_failed",
            "Windows could not register or start the receiver. An existing task may use another home.",
        ))),
        _ => Err(Reply::fail(
            Exit::Failed,
            "service_failed",
            "Windows could not stop or remove the receiver task",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_install_never_authorizes_removing_an_existing_task() {
        let reply = receiver_result(Some(1), true).unwrap_err();
        let steps = reply.get("next_steps").unwrap();
        assert_eq!(steps[0]["args"][2], "status");
        assert_eq!(steps[1]["args"][2], "uninstall");
        assert_eq!(steps[1]["ready"], false);
        assert_eq!(steps[1]["needs"], serde_json::json!(["approval"]));
        assert!(receiver_result(Some(44), true).is_err());
        assert!(!receiver_result(Some(44), false).unwrap());
        assert!(receiver_result(Some(1), false).is_err());
    }

    // The real script with a scheduler that, like Windows, forgets a task before its process ends.
    #[cfg(windows)]
    #[test]
    fn uninstall_waits_until_the_process_has_ended() {
        const SCHEDULER: &str = r#"
$process = Start-Process ping.exe '-n 3 127.0.0.1' -WindowStyle Hidden -PassThru
$task = [pscustomobject]@{} |
    Add-Member -PassThru ScriptMethod GetInstances { [pscustomobject]@{ EnginePID = $process.Id } } |
    Add-Member -PassThru ScriptMethod Stop { }
$folder = [pscustomobject]@{} |
    Add-Member -PassThru ScriptMethod GetTask { $task } |
    Add-Member -PassThru ScriptMethod DeleteTask { Write-Host "$($args[0]) ended: $($process.HasExited)" }
function New-Object {
    [pscustomobject]@{} |
        Add-Member -PassThru ScriptMethod Connect { } |
        Add-Member -PassThru ScriptMethod GetFolder { $folder }
}
"#;
        for service in [Service::Relay, Service::Serve] {
            let output = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(format!("{SCHEDULER}{SCRIPT}"))
                .env("PEERDROP_TASK_NAME", task_name(service))
                .env_remove("PEERDROP_TASK_XML")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            let name = task_name(service).trim_end_matches("current");
            assert!(said.starts_with(name), "{output:?}");
            assert!(said.trim_end().ends_with(" ended: True"), "{output:?}");
        }
    }

    #[test]
    fn relay_keeps_its_command() {
        assert_eq!(RELAY, "PeerDrop Relay");
        assert_eq!(
            relay_command(
                Path::new(r"C:\Program Files\peerdrop.exe"),
                Path::new(r"C:\my home\")
            ),
            r#""C:\Program Files\peerdrop.exe" --home "C:\my home\\" relay run"#
        );
    }

    #[test]
    fn receiver_is_interactive_and_restarts_without_a_time_limit() {
        let xml = receiver_xml(
            Path::new(r"C:\A & B\peerdrop.exe"),
            Path::new(r"C:\家 $x & 100%\"),
        )
        .expect("valid paths");
        assert!(xml.contains(r"<Command>C:\A &amp; B\peerdrop.exe</Command>"));
        assert!(xml.contains(
            r#"<Arguments>--home "C:\家 $x &amp; 100%\\" serve --no-events</Arguments>"#
        ));
        assert_eq!(xml.matches("<UserId>current</UserId>").count(), 2);
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert_eq!(
            xml.matches("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>")
                .count(),
            2
        );
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(xml.contains("<RestartOnFailure><Interval>PT1M</Interval><Count>255</Count>"));
        assert!(receiver_xml(Path::new(r"C:\p.exe"), Path::new(r"C:\%TEMP%")).is_err());
    }
}
