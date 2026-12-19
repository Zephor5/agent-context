//! Login registration is always explicit. It points at a staged CLI whose
//! only job at login is to find the current runtime (including after rollback).
use super::{Config, atomic, home, user_home};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::Path,
    process::{Command, ExitCode},
};

#[derive(clap::Subcommand)]
pub enum Action {
    /// Start now and register for future logins
    Install {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        port: Option<u16>,
    },
    /// Remove login registration without deleting the vault or stopping clients
    Uninstall {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
}

pub fn login(dir: &Path) -> Result<()> {
    let cfg: Config = serde_json::from_slice(&fs::read(dir.join("config.json"))?)?;
    ensure!(
        cfg.api == super::API && cfg.runtime.is_absolute(),
        "unsupported shared runtime"
    );
    let mut cmd = Command::new(&cfg.runtime);
    cmd.current_dir(dir)
        .env("AGENT_CONTEXT_HOME", dir)
        .env_remove("AGENT_CONTEXT_ROOT");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.arg("daemon").exec().into())
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        ensure!(
            cmd.arg("start")
                .creation_flags(0x08000000)
                .status()?
                .success(),
            "service failed to start"
        );
        Ok(())
    }
}

const MARKER: &str = "agent-context managed login";
fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn systemd_quote(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$")
    )
}
fn description(os: &str, exe: &str, dir: &str) -> String {
    match os {
        "macos" => format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- {MARKER} -->
<plist version="1.0"><dict>
<key>Label</key><string>io.github.zephor5.agent-context</string>
<key>ProgramArguments</key><array><string>{}</string><string>login</string><string>{}</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>
"#,
            escape_xml(exe),
            escape_xml(dir)
        ),
        "linux" => format!(
            "# {MARKER}\n[Unit]\nDescription=Agent Context\n[Service]\nExecStart={} login {}\n[Install]\nWantedBy=default.target\n",
            systemd_quote(exe),
            systemd_quote(dir)
        ),
        _ => format!("\"{exe}\" login \"{dir}\""),
    }
}

pub fn run(action: Action, root: Option<&Path>) -> Result<ExitCode> {
    let json = match &action {
        Action::Install { json, .. } | Action::Uninstall { json, .. } => *json,
    };
    match perform(action, root) {
        Ok(result) => {
            if json {
                println!("{result}")
            } else if result["dry_run"] == true {
                println!(
                    "{} {}\n{}",
                    result["action"].as_str().unwrap_or_default(),
                    result["path"].as_str().unwrap_or_default(),
                    result["preview"].as_str().unwrap_or_default()
                )
            } else {
                println!(
                    "Login startup {}",
                    if result["action"] == "install" {
                        "enabled"
                    } else {
                        "disabled"
                    }
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(_) if json => {
            println!(
                "{}",
                json!({"schema":1,"ok":false,"code":"startup_failed","next":"check_login_manager_and_permissions"})
            );
            Ok(ExitCode::from(2))
        }
        Err(e) => Err(e),
    }
}

fn perform(action: Action, root: Option<&Path>) -> Result<Value> {
    let os = env::consts::OS;
    let home_dir = user_home()?;
    let dir = home()?;
    let path = match os {
        "macos" => home_dir.join("Library/LaunchAgents/io.github.zephor5.agent-context.plist"),
        "linux" => env::var_os("XDG_CONFIG_HOME")
            .map(Into::into)
            .unwrap_or_else(|| home_dir.join(".config"))
            .join("systemd/user/agent-context.service"),
        "windows" => dir.join("login-task.txt"),
        _ => anyhow::bail!("unsupported login platform"),
    };
    let (install, dry, port) = match action {
        Action::Install { dry_run, port, .. } => (true, dry_run, port),
        Action::Uninstall { dry_run, .. } => (false, dry_run, None),
    };
    ensure!(
        path.is_absolute() && !path.is_symlink(),
        "unexpected startup path"
    );
    if os != "windows" && path.try_exists()? {
        ensure!(
            fs::read_to_string(&path)?.contains(MARKER),
            "refusing to replace unrelated startup file {}",
            path.display()
        );
    }
    let exe = if dry || !install {
        env::current_exe()?
    } else {
        super::ensure_running(root, port, false, false)?.0.runtime
    };
    let exe = exe.to_str().context("non-UTF8 runtime path")?;
    let directory = dir.to_str().context("non-UTF8 service path")?;
    ensure!(
        ![exe, directory].iter().any(|s| s.contains(['\n', '\r'])),
        "invalid startup path"
    );
    let text = description(os, exe, directory);
    let mut result = json!({"schema":1,"ok":true,"action":if install{"install"}else{"uninstall"},"dry_run":dry,"path":path});
    if dry {
        if install {
            result["preview"] = json!(text)
        }
        return Ok(result);
    }
    if os == "windows" {
        // Pass user paths through environment variables, never as script text.
        let script = r#"
$ErrorActionPreference='Stop'
$sid=[System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$name='Agent Context - '+$sid
$task=Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
if ($task -and $task.Description -ne 'agent-context managed login') {throw 'Task name already used'}
if ($env:AC_LOGIN_INSTALL -eq 'yes') {
  $action=New-ScheduledTaskAction -Execute $env:AC_LOGIN_EXE -Argument ('login "' + $env:AC_LOGIN_DIR + '"')
  $trigger=New-ScheduledTaskTrigger -AtLogOn -User $sid
  $principal=New-ScheduledTaskPrincipal -UserId $sid -LogonType Interactive -RunLevel Limited
  Register-ScheduledTask -TaskName $name -Action $action -Trigger $trigger -Principal $principal -Description 'agent-context managed login' -Force | Out-Null
} elseif ($task) { Unregister-ScheduledTask -TaskName $name -Confirm:$false }
"#;
        ensure!(
            Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .env("AC_LOGIN_EXE", exe)
                .env("AC_LOGIN_DIR", directory)
                .env("AC_LOGIN_INSTALL", if install { "yes" } else { "no" })
                .status()?
                .success(),
            "could not update login task"
        );
    } else if install {
        atomic(&path, text.as_bytes())?;
        if os == "linux" {
            ensure!(
                Command::new("systemctl")
                    .args(["--user", "enable", "agent-context.service"])
                    .status()?
                    .success(),
                "systemd user service enable failed"
            );
        }
    } else if path.try_exists()? {
        if os == "linux" {
            ensure!(
                Command::new("systemctl")
                    .args(["--user", "disable", "agent-context.service"])
                    .status()?
                    .success(),
                "systemd user service disable failed"
            );
        }
        fs::remove_file(path)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_arguments_are_escaped() {
        assert!(description("macos", "/path/a&b", "/a <d>").contains("a&amp;b"));
        assert!(
            description("linux", "/x $s%/cli", "/test")
                .contains("\"/x $$s%%/cli\" login \"/test\"")
        );
        assert_eq!(
            description("windows", "C:\\My App\\app.exe", "C:\\User Data"),
            "\"C:\\My App\\app.exe\" login \"C:\\User Data\""
        );
    }
}
