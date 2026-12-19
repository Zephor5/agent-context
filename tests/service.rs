//! Real CLI, loopback and child process tests. No global credentials, service
//! manager or developer configuration is read or modified.
mod common;
use common::TempDir;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

struct Sandbox(TempDir);
impl Sandbox {
    fn new() -> Self {
        let env = Self(TempDir::new("service"));
        env.vault("vault");
        env
    }
    fn dir(&self) -> &Path {
        self.0.path()
    }
    fn vault(&self, name: &str) -> PathBuf {
        let root = self.dir().join(name);
        for d in ["raw", "wiki"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("wiki/index.md"), format!("# {name}")).unwrap();
        root
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-context"));
        c.args(args)
            .current_dir(self.dir())
            .env("HOME", self.dir())
            .env("USERPROFILE", self.dir())
            .env("XDG_CONFIG_HOME", self.dir().join("config"))
            .env("XDG_DATA_HOME", self.dir().join("data"))
            .env_remove("AGENT_CONTEXT_HOME")
            .env_remove("AGENT_CONTEXT_ROOT")
            .env_remove("CODEX_HOME")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        c
    }
    fn run(&self, args: &[&str]) -> String {
        let output = self.cmd(args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
    fn fails(&self, args: &[&str]) -> String {
        let output = self.cmd(args).output().unwrap();
        assert!(!output.status.success(), "{args:?}");
        String::from_utf8(output.stderr).unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run(args)).unwrap()
    }
    fn start(&self) -> Value {
        self.json(&[
            "start",
            "--root",
            "vault",
            "--port",
            "0",
            "--json",
            "--credentials",
        ])
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = self.cmd(&["stop"]).output();
    }
}
fn client() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into()
}
fn post(url: &str, key: &str, data: &Value) -> (u16, Value) {
    let mut r = client()
        .post(url)
        .header("Authorization", format!("Bearer {key}"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .send(data.to_string().as_bytes())
        .unwrap();
    let body = r.body_mut().read_to_vec().unwrap();
    (
        r.status().as_u16(),
        serde_json::from_slice(&body).unwrap_or_default(),
    )
}
fn call(info: &Value, name: &str, arguments: Value) -> Value {
    let url = format!("{}/mcp", info["url"].as_str().unwrap());
    let (status, v) = post(
        &url,
        info["connection"]["mcp"].as_str().unwrap(),
        &json!({"id":42,"jsonrpc":"2.0","method":"tools/call","params":{"name":name,"arguments":arguments}}),
    );
    assert_eq!(status, 200, "{v}");
    assert_ne!(v["result"]["isError"], true, "{v}");
    serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn web_remembers_vault_and_starts_on_loopback() {
    let tmp = Sandbox::new();
    let output = tmp.run(&["web", "--port", "0", "--no-open", "--root", "vault"]);
    let (url, ticket) = output
        .lines()
        .next()
        .unwrap()
        .strip_prefix("Agent Context: ")
        .unwrap()
        .split_once("/#ticket=")
        .unwrap();
    assert!(url.starts_with("http://127.0.0.1:"));
    let saved: Value =
        serde_json::from_slice(&fs::read(tmp.dir().join("config/agent-context/web.json")).unwrap())
            .unwrap();
    assert_eq!(
        saved["root"],
        tmp.dir()
            .join("vault")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert!(tmp.run(&["web", "--no-open"]).contains(url));
    let session = format!("{url}/_session");
    let (status, result) = post(&session, ticket, &Value::Null);
    assert_eq!(status, 200);
    assert_eq!(post(&session, ticket, &Value::Null).0, 401);
    let token = result["session"].as_str().unwrap();
    let catalog = format!("{url}/api/catalog");
    assert_eq!(client().get(&catalog).call().unwrap().status(), 401);
    let mut r = client()
        .get(&catalog)
        .header("authorization", format!("Bearer {token}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.body_mut()
            .read_to_string()
            .unwrap()
            .contains("wiki/index.md")
    );
    assert_eq!(post(&format!("{url}/mcp"), token, &Value::Null).0, 401);
    assert_eq!(post(&format!("{url}/_stop"), token, &Value::Null).0, 401);
}

#[test]
fn single_process_scoped_transport_and_restart() {
    let tmp = Sandbox::new();
    let children = (0..5)
        .map(|_| {
            tmp.cmd(&["start", "--root", "vault", "--port", "0", "--json"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect::<Vec<_>>();
    let info = tmp.start();
    for child in children {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(info["pid"], v["pid"]);
        assert_eq!(info["url"], v["url"]);
        assert!(v.get("connection").is_none());
    }
    let url = info["url"].as_str().unwrap();
    let token = info["connection"]["mcp"].as_str().unwrap();
    for path in ["/_stop", "/_status", "/api/catalog", "/api/git"] {
        assert_eq!(post(&format!("{url}{path}"), token, &Value::Null).0, 401);
    }
    let r = client()
        .post(format!("{url}/mcp"))
        .header("Origin", "https://wrong.invalid")
        .header("Authorization", format!("Bearer {token}"))
        .send_empty()
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        call(
            &info,
            "board_put",
            json!({"key":"shared","value":"one","expect_version":0})
        )["version"],
        1
    );
    tmp.vault("other");
    assert!(
        tmp.fails(&["start", "--root", "other"])
            .contains("not registered")
    );
    let second = tmp.json(&[
        "start",
        "--root",
        "other",
        "--add-vault",
        "--json",
        "--credentials",
    ]);
    assert_eq!(second["pid"], info["pid"]);
    assert_eq!(call(&second, "board_list", json!({})), json!([]));
    assert_eq!(
        call(&info, "board_read", json!({"key":"shared"}))["value"],
        "one"
    );
    tmp.run(&["restart"]);
    let restarted = tmp.start();
    assert_eq!(info["url"], restarted["url"]);
    assert_ne!(info["pid"], restarted["pid"]);
    assert_eq!(info["connection"], restarted["connection"]);
    assert_eq!(
        call(&info, "board_read", json!({"key":"shared"}))["value"],
        "one"
    );
    tmp.run(&["stop"]);
    assert_eq!(tmp.json(&["status", "--json"])["running"], false);
}

#[test]
fn refuses_occupied_ports_without_forking_a_second_vault() {
    let tmp = Sandbox::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    assert!(
        tmp.fails(&["start", "--port", &port, "--init-if-missing"])
            .contains("unavailable")
    );
    assert!(!tmp.dir().join("data/agent-context/vault").exists());
    let info = tmp.start();
    assert!(
        tmp.fails(&["restart", "--port", &port])
            .contains("unavailable")
    );
    assert_eq!(info["pid"], tmp.start()["pid"]);
    assert!(
        tmp.fails(&["start", "--port", &port])
            .contains("shared port")
    );
}

#[test]
fn old_stdio_entry_points_use_the_registered_backend() {
    let tmp = Sandbox::new();
    let info = tmp.start();
    for (args, request) in [
        (
            vec!["serve"],
            json!({"id":1,"jsonrpc":"2.0","method":"tools/call","params":{"name":"board_list","arguments":{}}}),
        ),
        (
            vec!["web", "--stdio"],
            json!({"method":"GET","path":"/api/catalog"}),
        ),
    ] {
        let mut child = tmp
            .cmd(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(reply["status"] == 200 || reply["result"]["content"][0]["text"] == "[]");
    }
    let status = tmp.json(&["status", "--json"]);
    assert_eq!(status["pid"], info["pid"]);
    assert_eq!(status["requests"], 2);
}

fn write_file(file: &Path, body: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, body).unwrap();
}
#[test]
fn migration_is_private_idempotent_and_reversible() {
    let tmp = Sandbox::new();
    let vault = tmp.dir().join("vault");
    let path = serde_json::to_string(&vault).unwrap();
    let toml = tmp.dir().join(".codex/config.toml");
    let original = format!(
        "# preserve comment\n[mcp_servers.agent-context]\ncommand='agent-context'\nargs=['serve']\ndefault_tools_approval_mode='approve'\n[mcp_servers.agent-context.env]\nAGENT_CONTEXT_ROOT={path}\n[other]\nflag=true\n"
    );
    write_file(&toml, &original);
    let json=json!({"mcpServers":{"agent-context":{"command":"agent-context","args":["--root",vault,"serve"],"autoApprove":["board_list"]},"other":{"command":"other"}}}).to_string();
    let kiro = tmp.dir().join(".kiro/settings/mcp.json");
    let agy = tmp.dir().join(".gemini/config/mcp_config.json");
    let crew = tmp.dir().join(".kiro/crew/mcp.json");
    let role = tmp.dir().join(".kiro/agents/kirocrew.json");
    for f in [&kiro, &agy, &crew, &role] {
        write_file(f, &json)
    }
    let preview = tmp.run(&["migrate", "--dry-run"]);
    assert!(preview.contains("managed agent"));
    assert!(!tmp.dir().join("config/agent-context").exists());
    assert_eq!(fs::read_to_string(&toml).unwrap(), original);
    assert!(
        tmp.run(&["migrate", "--apply", "--port", "0"])
            .contains("Migrated 4")
    );
    let info = tmp.start();
    let token = info["connection"]["mcp"].as_str().unwrap();
    let switched = fs::read_to_string(&toml).unwrap();
    assert!(
        switched.contains("preserve comment")
            && switched.contains("default_tools_approval_mode")
            && switched.contains(token)
    );
    let server: Value = toml_edit::de::from_str(&switched).unwrap();
    assert_eq!(server["other"]["flag"], true);
    assert!(
        server["mcp_servers"]["agent-context"]
            .get("command")
            .is_none()
    );
    for (file, key) in [(&kiro, "url"), (&agy, "serverUrl")] {
        let doc: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        let entry = &doc["mcpServers"]["agent-context"];
        assert!(entry[key].as_str().unwrap().ends_with("/mcp"));
        assert_eq!(entry["autoApprove"], json!(["board_list"]));
        assert!(entry.get("args").is_none());
        assert_eq!(doc["mcpServers"]["other"]["command"], "other");
    }
    assert_eq!(fs::read_to_string(role).unwrap(), json);
    assert!(!tmp.run(&["doctor"]).contains(token));
    assert!(!tmp.run(&["status", "--json"]).contains(token));
    assert!(tmp.run(&["client-config", "codex"]).contains(token));
    assert!(tmp.run(&["migrate", "--apply"]).contains("Nothing"));
    tmp.run(&["restart", "--rotate-credentials"]);
    assert!(tmp.run(&["migrate", "--apply"]).contains("Migrated 4"));
    let rotated = fs::read_to_string(&toml).unwrap();
    assert!(!rotated.contains(token));
    assert!(rotated.contains(tmp.start()["connection"]["mcp"].as_str().unwrap()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["config.json", "migration-backup.json"] {
            let f = tmp.dir().join("config/agent-context").join(name);
            assert_eq!(fs::metadata(f).unwrap().permissions().mode() & 0o077, 0);
        }
    }
    let touched = rotated.replace("127.0.0.1", "localhost");
    assert_ne!(touched, rotated);
    write_file(&toml, &touched);
    assert!(tmp.fails(&["migrate", "--rollback"]).contains("refusing"));
    assert!(fs::read_to_string(&toml).unwrap() == touched);
    write_file(&toml, &rotated);
    tmp.run(&["migrate", "--rollback"]);
    assert_eq!(fs::read_to_string(toml).unwrap(), original);
    for f in [kiro, agy, crew] {
        assert_eq!(fs::read_to_string(f).unwrap(), json)
    }
    assert_eq!(fs::read_dir(vault.join("raw")).unwrap().count(), 0);
    assert!(!vault.join("board").exists());
}

#[test]
fn separate_old_vaults_require_a_choice() {
    let tmp = Sandbox::new();
    let second = tmp.vault("alternate");
    write_file(
        &tmp.dir().join("config/agent-context/web.json"),
        &json!({"root":tmp.dir().join("vault")}).to_string(),
    );
    let config = tmp.dir().join(".dsh/profiles/desktop/cordis.patch.yml");
    write_file(
        &config,
        &format!(
            "- id: mcp-agent-context\n  config:\n    vaultRoot: {}\n",
            serde_json::to_string(&second).unwrap()
        ),
    );
    assert!(
        tmp.fails(&["start", "--init-if-missing", "--port", "0"])
            .contains("multiple existing")
    );
    assert!(!tmp.dir().join("data/agent-context/vault").exists());
    tmp.start();
    assert_eq!(
        tmp.json(&["status", "--json"])["vaults"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(!tmp.dir().join("data/agent-context/vault").exists());
}

#[test]
fn service_registration_preview_has_no_effects() {
    let tmp = Sandbox::new();
    tmp.run(&["service", "install", "--dry-run"]);
    tmp.run(&["service", "uninstall", "--dry-run"]);
    assert!(!tmp.dir().join("Library").exists());
    assert!(!tmp.dir().join("config").exists());
}

#[test]
fn failed_runtime_switch_restores_working_daemon() {
    let tmp = Sandbox::new();
    let before = tmp.start();
    let prev = tmp.dir().join("config/agent-context/previous-runtime.json");
    let broken = tmp.dir().join("not-a-program.exe");
    write_file(&broken, "invalid");
    write_file(&prev, &serde_json::to_string(&broken).unwrap());
    tmp.fails(&["restart", "--rollback"]);
    let active = tmp.json(&["status", "--json"]);
    assert_eq!(active["running"], true);
    assert_eq!(active["runtime"], before["runtime"]);
    assert_eq!(call(&before, "board_list", json!({})), json!([]));
}

fn setup_error(tmp: &Sandbox, args: &[&str]) -> Value {
    let output = tmp.cmd(args).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty(), "unexpected diagnostics");
    let err: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(err["ok"], false);
    assert_eq!(err["schema"], 1);
    assert!(err["next"].is_string());
    err
}

#[test]
fn setup_clean_home_preview_check_and_selective_rollback() {
    let tmp = Sandbox::new();
    let client = "codex,kiro,agy";
    let dir = tmp.dir();
    let codex = dir.join(".codex/config.toml");
    let agy = dir.join(".gemini/config/mcp_config.json");
    let kiro = dir.join(".kiro/settings/mcp.json");
    let rules = dir.join(".codex/AGENTS.md");
    let caps = tmp.json(&["capabilities", "--json"]);
    assert_eq!(caps["setup"]["schema"], 1);
    assert_eq!(tmp.json(&["doctor", "--json"])["verified"], false);
    let preview = tmp.json(&["setup", "--client", client, "--rules", "--json"]);
    assert_eq!(preview["mode"], "preview");
    assert_eq!(preview["actions"].as_array().unwrap().len(), 6);
    assert_eq!(preview["create_vault"], true);
    assert_eq!(
        setup_error(&tmp, &["setup", "--client", client, "--check"])["code"],
        "service_stopped"
    );
    assert!(!dir.join("config").exists());
    assert!(!dir.join("data").exists());
    assert!(!codex.exists());
    let before = "# Preserve\n\nlocal preference\n";
    write_file(&rules, before);
    let args = [
        "setup", "--client", client, "--rules", "--apply", "--port", "0", "--json",
    ];
    let report = tmp.json(&args);
    assert_eq!(report["changed"], true);
    assert_eq!(report["verified"], true);
    assert_eq!(report["client_reload_required"], true);
    let vault = PathBuf::from(report["vault"].as_str().unwrap());
    assert_eq!(
        vault,
        dir.join("data/agent-context/vault").canonicalize().unwrap()
    );
    let doc: Value = toml_edit::de::from_str(&fs::read_to_string(&codex).unwrap()).unwrap();
    let entry = &doc["mcp_servers"]["agent-context"];
    let auth = entry["http_headers"]["Authorization"].as_str().unwrap();
    assert!(auth.starts_with("Bearer "));
    assert!(entry.get("default_tools_approval_mode").is_none());
    for (file, key) in [(&kiro, "url"), (&agy, "serverUrl")] {
        let v: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        let server = &v["mcpServers"]["agent-context"];
        assert_eq!(server[key], entry["url"]);
        assert_eq!(server["headers"]["Authorization"], auth);
        assert!(server.get("autoApprove").is_none());
    }
    let text = fs::read_to_string(&rules).unwrap();
    assert!(
        text.starts_with(before)
            && text.contains("仅在用户明确要求")
            && !text.contains("用户已授权自动")
    );
    assert!(
        fs::read_to_string(dir.join(".gemini/config/rules/agent-context.md"))
            .unwrap()
            .starts_with("---\ntrigger: always_on\n---")
    );
    let repeated = tmp.json(&args);
    assert_eq!(repeated["changed"], false);
    assert_eq!(report["service"]["pid"], repeated["service"]["pid"]);
    let check = tmp.json(&["setup", "--client", client, "--rules", "--check"]);
    assert_eq!(check["verified"], true);
    let doctor = tmp.json(&["doctor", "--json"]);
    assert_eq!(doctor["verified"], true);
    for item in [&report, &check, &repeated, &doctor] {
        assert!(!item.to_string().contains(&auth[7..]));
    }
    let auto = tmp.json(&["setup", "--client", "codex", "--apply", "--auto-capture"]);
    assert_eq!(auto["changed"], true);
    let granted = fs::read_to_string(&rules).unwrap();
    assert_eq!(granted.matches("agent-context:begin").count(), 1);
    assert!(granted.contains("用户已授权自动"));
    let rollback = tmp.json(&["setup", "--client", "codex", "--rollback"]);
    assert_eq!(rollback["changed"], true);
    assert_eq!(fs::read_to_string(&rules).unwrap(), before);
    assert!(!codex.exists() && kiro.exists() && agy.exists());
    assert_eq!(
        tmp.json(&["setup", "--client", "codex", "--rollback"])["changed"],
        false
    );
    tmp.run(&["setup", "--client", "kiro,agy", "--rollback"]);
    assert!(!kiro.exists() && !agy.exists());
    assert!(vault.join("wiki/index.md").exists());
    assert_eq!(
        fs::read_dir(vault.join("raw"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|p| p.path().extension().is_some_and(|s| s == "md"))
            .count(),
        0
    );
    assert!(!vault.join("board").exists());
    assert_eq!(tmp.json(&["status", "--json"])["running"], true);
}

#[test]
fn setup_migrates_only_requested_client_and_preserves_approval_policy() {
    let tmp = Sandbox::new();
    let root = tmp.dir().join("vault");
    let old = format!(
        "# local settings\n[mcp_servers.agent-context]\ncommand='agent-context'\nargs=['serve']\nenabled=false\ndefault_tools_approval_mode='prompt'\n[mcp_servers.agent-context.env]\nAGENT_CONTEXT_ROOT={}\n[mcp_servers.other]\ncommand='some-other-tool'\n",
        serde_json::to_string(&root).unwrap()
    );
    let file = tmp.dir().join(".codex/config.toml");
    write_file(&file, &old);
    let existing = tmp.dir().join(".kiro/settings/mcp.json");
    let other=json!({"mcpServers":{"agent-context":{"command":"agent-context","args":["serve"],"disabled":true,"autoApprove":["board_list"]}}}).to_string();
    write_file(&existing, &other);
    let rules = tmp.dir().join(".codex/AGENTS.md");
    write_file(&rules, "# agent-context\nUser-authored instructions");
    let result = tmp.json(&[
        "setup", "--client", "codex", "--apply", "--port", "0", "--rules",
    ]);
    assert_eq!(
        result["vault"],
        root.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(result["rules_review_required"], true);
    assert_eq!(
        fs::read_to_string(rules).unwrap(),
        "# agent-context\nUser-authored instructions"
    );
    assert_eq!(fs::read_to_string(&existing).unwrap(), other);
    let new = fs::read_to_string(&file).unwrap();
    assert!(new.contains("# local settings"));
    let v: Value = toml_edit::de::from_str(&new).unwrap();
    assert_eq!(v["mcp_servers"]["other"]["command"], "some-other-tool");
    let server = &v["mcp_servers"]["agent-context"];
    assert_eq!(server["enabled"], true);
    assert_eq!(server["default_tools_approval_mode"], "prompt");
    assert!(server.get("command").is_none());
    tmp.run(&["setup", "--client", "kiro", "--apply"]);
    let v: Value = serde_json::from_slice(&fs::read(&existing).unwrap()).unwrap();
    assert_eq!(v["mcpServers"]["agent-context"]["disabled"], false);
    assert_eq!(
        v["mcpServers"]["agent-context"]["autoApprove"],
        json!(["board_list"])
    );
    tmp.run(&["restart", "--rotate-credentials"]);
    let refreshed = tmp.json(&["setup", "--client", "codex,kiro", "--apply"]);
    assert_eq!(refreshed["changed"], true);
    tmp.run(&["setup", "--client", "codex,kiro", "--rollback"]);
    assert_eq!(fs::read_to_string(file).unwrap(), old);
    assert_eq!(fs::read_to_string(existing).unwrap(), other);
}

#[test]
fn setup_reports_obstructions_without_leaking_credentials_or_clobbering_edits() {
    let tmp = Sandbox::new();
    let file = tmp.dir().join(".gemini/config/mcp_config.json");
    let foreign=json!({"mcpServers":{"agent-context":{"serverUrl":"https://other.invalid/mcp","headers":{"Authorization":"Bearer never-log"}}}}).to_string();
    write_file(&file, &foreign);
    let err = setup_error(
        &tmp,
        &["setup", "--client", "codex,agy", "--apply", "--port", "0"],
    );
    assert_eq!(err["code"], "registration_conflict");
    assert!(!err.to_string().contains("never-log"));
    assert_eq!(fs::read_to_string(&file).unwrap(), foreign);
    assert!(!tmp.dir().join(".codex/config.toml").exists());
    assert!(!tmp.dir().join("data").exists());
    assert_eq!(
        setup_error(&tmp, &["setup", "--client", "unavailable", "--json"])["code"],
        "invalid_arguments"
    );
    let conf = tmp.dir().join(".codex/config.toml");
    write_file(&conf, "malformed = [\n");
    assert_eq!(
        setup_error(&tmp, &["setup", "--client", "codex", "--dry-run"])["code"],
        "invalid_config"
    );
    write_file(&conf, "# blank\n");
    tmp.run(&[
        "setup", "--client", "codex", "--apply", "--rules", "--port", "0",
    ]);
    let after = fs::read_to_string(&conf)
        .unwrap()
        .replace("127.0.0.1", "localhost");
    write_file(&conf, &after);
    assert_eq!(
        setup_error(&tmp, &["setup", "--client", "codex", "--rollback"])["code"],
        "rollback_conflict"
    );
    assert_eq!(fs::read_to_string(&conf).unwrap(), after);
    assert!(tmp.dir().join(".codex/AGENTS.md").exists());
    assert_eq!(
        tmp.json(&["service", "install", "--dry-run", "--json"])["dry_run"],
        true
    );
}

#[test]
fn setup_recognizes_antigravity_url_alias_and_writes_only_server_url() {
    let tmp = Sandbox::new();
    tmp.start();
    let path = tmp.dir().join(".gemini/config/mcp_config.json");
    let mut doc = tmp.json(&["client-config", "agy"]);
    let server = &mut doc["mcpServers"]["agent-context"];
    let url = server.as_object_mut().unwrap().remove("serverUrl").unwrap();
    server["url"] = url.clone();
    let original = doc.to_string();
    write_file(&path, &original);
    let check = ["setup", "--client", "agy", "--check"];
    let apply = ["setup", "--client", "agy", "--apply"];
    assert_eq!(tmp.json(&check)["verified"], true);
    assert_eq!(tmp.json(&apply)["changed"], false);
    assert!(fs::read_to_string(&path).unwrap() == original);

    // A second endpoint is ambiguous even if both spellings point to the same URL.
    doc["mcpServers"]["agent-context"]["serverUrl"] = url.clone();
    write_file(&path, &doc.to_string());
    assert_eq!(setup_error(&tmp, &apply)["code"], "registration_conflict");

    let server = doc["mcpServers"]["agent-context"].as_object_mut().unwrap();
    server.remove("serverUrl");
    server.insert("disabled".to_owned(), json!(true));
    write_file(&path, &doc.to_string());
    assert_eq!(tmp.json(&apply)["changed"], true);
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let entry = &saved["mcpServers"]["agent-context"];
    assert_eq!(entry["serverUrl"], url);
    assert!(entry.get("url").is_none());
    assert_eq!(entry["disabled"], false);
    assert_eq!(tmp.json(&check)["verified"], true);
}

#[test]
fn unrelated_invalid_crew_config_does_not_block_kiro_setup() {
    let tmp = Sandbox::new();
    let crew = tmp.dir().join(".kiro/crew/mcp.json");
    let invalid = r#"{"mcpServers":{"unrelated":{"args":["agent-context"]"#;
    write_file(&crew, invalid);
    let args = ["setup", "--client", "kiro", "--apply", "--port", "0"];
    assert_eq!(tmp.json(&args)["verified"], true);
    assert_eq!(
        tmp.json(&["setup", "--client", "kiro", "--check"])["verified"],
        true
    );
    assert_eq!(fs::read_to_string(&crew).unwrap(), invalid);
    assert!(tmp.dir().join(".kiro/settings/mcp.json").exists());
    // Don't ignore a malformed declaration of our own server.
    write_file(&crew, r#"{"mcpServers":{"agent-context": "#);
    assert_eq!(setup_error(&tmp, &args)["code"], "invalid_config");
}

#[cfg(unix)]
#[test]
fn unrelated_crew_symlink_is_not_a_setup_target() {
    let tmp = Sandbox::new();
    let crew = tmp.dir().join(".kiro/crew/mcp.json");
    let dotfile = tmp.dir().join("dotfiles/crew.json");
    let other = r#"{"mcpServers":{"other":{"command":"other"}}}"#;
    write_file(&dotfile, other);
    fs::create_dir_all(crew.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&dotfile, &crew).unwrap();
    let args = ["setup", "--client", "kiro", "--apply", "--port", "0"];
    assert_eq!(tmp.json(&args)["verified"], true);
    assert!(crew.is_symlink());
    assert_eq!(fs::read_to_string(&dotfile).unwrap(), other);
    write_file(
        &dotfile,
        r#"{"mcpServers":{"agent-wiki":{"command":"agent-wiki","args":["serve"]}}}"#,
    );
    assert_eq!(setup_error(&tmp, &args)["code"], "symlink");
}

#[test]
fn stdio_bridge_reports_failed_requests_and_keeps_reading() {
    let tmp = Sandbox::new();
    tmp.start();
    let mut child = tmp
        .cmd(&["serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let oversized = "x".repeat(2 * 1024 * 1024 + 1);
    let bad = json!({"id":"expensive","jsonrpc":"2.0","method":"tools/call","params":{"name":"board_list","arguments":{"query":oversized}}});
    let notification = json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{"oversized":oversized}});
    let good = json!({"id":9,"jsonrpc":"2.0","method":"tools/list","params":{}});
    for request in [bad, notification, good] {
        writeln!(input, "{request}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["id"], "expensive");
    assert_eq!(replies[0]["jsonrpc"], "2.0");
    assert!(replies[0]["error"]["code"].is_number());
    assert!(
        replies[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("413")
    );
    assert_eq!(replies[1]["id"], 9);
    assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 8);
}

#[test]
fn stdio_bridge_survives_bad_input_vault_outage_and_service_restart() {
    use std::io::{BufRead, BufReader};
    let tmp = Sandbox::new();
    tmp.start();
    let mut child = tmp
        .cmd(&["serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    {
        let mut send = |line: &str| -> Value {
            writeln!(input, "{line}").unwrap();
            serde_json::from_str(&output.next().unwrap().unwrap()).unwrap()
        };
        let parse_error = send("{");
        assert_eq!(parse_error["error"]["code"], -32700);
        assert!(parse_error["id"].is_null());
        let request =
            |id| json!({"id":id,"jsonrpc":"2.0","method":"tools/list","params":{}}).to_string();
        let vault = tmp.dir().join("vault");
        let moved = tmp.dir().join("moved");
        fs::rename(&vault, &moved).unwrap();
        let failed = send(&request(1));
        assert_eq!(failed["id"], 1);
        assert!(failed["error"]["message"].as_str().unwrap().contains("503"));
        fs::rename(&moved, &vault).unwrap();
        tmp.run(&["stop"]);
        let offline = send(&request(2));
        assert_eq!(offline["id"], 2);
        assert_eq!(offline["error"]["code"], -32000);
        tmp.start();
        let recovered = send(&request(3));
        assert_eq!(recovered["id"], 3);
        assert_eq!(recovered["result"]["tools"].as_array().unwrap().len(), 8);
    }
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn setup_and_migrate_rotate_and_undo_only_owned_parts() {
    for setup in [true, false] {
        let tmp = Sandbox::new();
        let vault = tmp.dir().join("vault");
        let codex = tmp.dir().join(".codex/config.toml");
        let agy = tmp.dir().join(".gemini/config/mcp_config.json");
        let rules = tmp.dir().join(".codex/AGENTS.md");
        let old = if setup {
            "# custom\n[other]\nflag=true\n".to_string()
        } else {
            format!(
                "[mcp_servers.agent-context]\ncommand='agent-context'\nargs=['serve','--root',{}]\n[other]\nflag=true\n",
                serde_json::to_string(&vault).unwrap()
            )
        };
        write_file(&codex, &old);
        if !setup {
            write_file(&agy,&json!({"mcpServers":{"agent-context":{"command":"agent-context","args":["--root",vault,"serve"]}}}).to_string());
        }
        let apply = if setup {
            vec![
                "setup",
                "--client",
                "codex,agy",
                "--apply",
                "--port",
                "0",
                "--root",
                "vault",
                "--rules",
            ]
        } else {
            vec!["migrate", "--apply", "--port", "0"]
        };
        tmp.run(&apply);
        let before = fs::read_to_string(&codex).unwrap();
        write_file(
            &codex,
            &format!("{before}\n[projects.\"/tmp/project\"]\ntrust_level='trusted'\n"),
        );
        let mut other: Value = serde_json::from_slice(&fs::read(&agy).unwrap()).unwrap();
        other["mcpServers"]["extra"] = json!({"command":"keep-me"});
        write_file(&agy, &other.to_string());
        if setup {
            write_file(
                &rules,
                &format!(
                    "{}# Personal\nkeep this\n",
                    fs::read_to_string(&rules).unwrap()
                ),
            );
            tmp.run(&["setup", "--client", "codex", "--auto-capture", "--apply"]);
            assert!(fs::read_to_string(&rules).unwrap().contains("keep this"));
        }
        tmp.run(&["restart", "--rotate-credentials"]);
        tmp.run(&apply);
        let token = tmp.start()["connection"]["mcp"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(!before.contains(&token));
        for path in [&codex, &agy] {
            assert!(fs::read_to_string(path).unwrap().contains(&token))
        }
        assert_eq!(
            tmp.json(&["setup", "--client", "codex,agy", "--check"])["verified"],
            true
        );
        let updated = fs::read_to_string(&codex).unwrap();
        write_file(&codex, &format!("{updated}\n[preferences]\nactive=true\n"));
        if setup {
            tmp.run(&["setup", "--client", "codex,agy", "--rollback"]);
            let text = fs::read_to_string(rules).unwrap();
            assert!(!text.contains("agent-context:begin") && text.contains("keep this"));
        } else {
            tmp.run(&["migrate", "--rollback"]);
        }
        let doc: Value = toml_edit::de::from_str(&fs::read_to_string(codex).unwrap()).unwrap();
        assert_eq!(doc["projects"]["/tmp/project"]["trust_level"], "trusted");
        assert_eq!(doc["preferences"]["active"], true);
        assert_eq!(doc["other"]["flag"], true);
        let json: Value = serde_json::from_slice(&fs::read(agy).unwrap()).unwrap();
        assert_eq!(json["mcpServers"]["extra"]["command"], "keep-me");
        if setup {
            assert!(
                doc["mcp_servers"]["agent-context"].is_null()
                    && json["mcpServers"]["agent-context"].is_null()
            )
        } else {
            assert_eq!(
                doc["mcp_servers"]["agent-context"]["command"],
                "agent-context"
            );
            assert_eq!(
                json["mcpServers"]["agent-context"]["command"],
                "agent-context"
            )
        }
    }
}

#[test]
fn setup_respects_cwd_and_reports_vault_identity() {
    let tmp = Sandbox::new();
    let root = tmp.dir().join("vault");
    write_file(&root.join("wiki/guide.md"), "# setup-current-vault");
    let run = |flags: &[&str]| {
        let out = tmp.cmd(flags).current_dir(&root).output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let preview = run(&["setup", "--client", "codex", "--dry-run"]);
    assert_eq!(preview["create_vault"], false);
    assert_eq!(preview["vault_info"]["wiki_pages"], 1);
    let first = run(&["setup", "--client", "codex", "--apply", "--port", "0"]);
    assert_eq!(
        first["vault"],
        root.canonicalize().unwrap().to_str().unwrap()
    );
    assert!(!tmp.dir().join("data/agent-context/vault").exists());
    let info = tmp.start();
    assert_eq!(info["pid"], first["service"]["pid"]);
    assert_eq!(
        call(
            &info,
            "wiki_search",
            json!({"terms":["setup-current-vault"]})
        )[0]["path"],
        "wiki/guide.md"
    );
    assert_eq!(info["upgrade_available"], false);
    assert_eq!(info["compatible"], true);
    let other = tmp.vault("second");
    let err = tmp
        .cmd(&["setup", "--client", "kiro", "--apply"])
        .current_dir(other)
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&err.stdout).unwrap()["code"],
        "multiple_vaults"
    );
    assert!(!tmp.dir().join(".kiro/settings/mcp.json").exists());
}

#[test]
fn different_xdg_profiles_share_the_default_and_legacy_web_selection() {
    let tmp = Sandbox::new();
    let second = tmp.vault("second");
    let start = |xdg: &str| {
        let out = tmp
            .cmd(&["start", "--root", "vault", "--port", "0", "--json"])
            .env("XDG_CONFIG_HOME", tmp.dir().join(xdg))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let one = start("gui");
    let two = start("shell");
    assert_eq!(one["pid"], two["pid"]);
    assert_eq!(one["url"], two["url"]);
    for args in [
        vec!["--root", "second", "start", "--add-vault", "--json"],
        vec!["start", "--root", "second", "--add-vault", "--json"],
    ] {
        assert_eq!(tmp.json(&args)["pid"], one["pid"]);
    }
    tmp.fails(&["start", "--add-vault"]);
    tmp.run(&["web", "--root", second.to_str().unwrap(), "--no-open"]);
    let legacy: Value =
        serde_json::from_slice(&fs::read(tmp.dir().join("gui/agent-context/web.json")).unwrap())
            .unwrap();
    assert_eq!(legacy["root"], one["root"]);
    assert_eq!(tmp.json(&["status", "--json"])["root"], one["root"]);
}

#[test]
fn empty_cleanup_does_not_select_a_config_location_or_create_locks() {
    let tmp = Sandbox::new();
    tmp.run(&["stop"]);
    let result = tmp.json(&["setup", "--client", "codex", "--rollback", "--json"]);
    assert_eq!(result["changed"], false);
    assert_eq!(result["restored"], json!([]));
    assert_eq!(result["next"], "none");
    assert!(
        tmp.fails(&["migrate", "--rollback"])
            .contains("no migration to roll back")
    );
    assert!(
        tmp.fails(&["restart", "--rollback"])
            .contains("not configured")
    );
    for d in [".config", "config"] {
        assert!(!tmp.dir().join(d).exists(), "unexpected state in {d}");
    }

    let first = tmp
        .cmd(&["start", "--root", "vault", "--port", "0", "--json"])
        .env("XDG_CONFIG_HOME", tmp.dir().join("other"))
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(tmp.dir().join("other/agent-context/config.json").is_file());
    let info: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(tmp.json(&["status", "--json"])["pid"], info["pid"]);
}

#[test]
fn rollback_finds_an_interrupted_setup_even_without_service_config() {
    let tmp = Sandbox::new();
    let journal = tmp.dir().join("config/agent-context/setup-pending.json");
    let codex = tmp.dir().join(".codex/config.toml");
    let original = "# previous configuration\n";
    write_file(&codex, original);
    write_file(
        &journal,
        &json!([{
            "path":codex, "original":original, "after":"not-applied", "root":tmp.dir().join("vault")
        }])
        .to_string(),
    );
    assert!(
        tmp.fails(&["migrate", "--rollback"])
            .contains("interrupted setup")
    );
    assert!(journal.exists());
    let report = tmp.json(&["setup", "--client", "codex", "--rollback"]);
    assert_eq!(report["restored"], json!([codex]));
    assert_eq!(fs::read_to_string(&codex).unwrap(), original);
    assert!(!journal.exists());
}
