//! Explicit migration of user-owned client entries only. Never rewrite
//! generated Crew definitions, DSH profiles, unrelated commands or vault data.
mod ownership;
pub mod setup;
use crate::service::{self, Config, Mount};
use anyhow::{Context, Result, bail, ensure};
use ownership::Managed;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use toml_edit::DocumentMut;

const MIGRATION_BACKUP: &str = "migration-backup.json";
const MIGRATION_PENDING: &str = "migration-pending.json";
const SETUP_BACKUP: &str = "setup-backup.json";
const SETUP_PENDING: &str = "setup-pending.json";
const NO_MIGRATION: &str = "no migration to roll back";

#[derive(clap::Args)]
pub struct Options {
    /// Inspect only (default). No locks, backups, service or directories created.
    #[arg(long, conflicts_with_all=["apply","rollback"])]
    dry_run: bool,
    /// Back up client files, verify HTTP tools, then switch supported entries
    #[arg(long, conflicts_with = "rollback")]
    apply: bool,
    /// Restore the last client snapshot unless a file changed after migration
    #[arg(long)]
    rollback: bool,
    /// Initial service port (0 selects a free port once)
    #[arg(long, conflicts_with = "rollback")]
    port: Option<u16>,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Client {
    Codex,
    #[value(alias = "kiro-crew")]
    Kiro,
    #[value(alias = "agy")]
    Antigravity,
    #[value(skip)]
    Crew,
}
pub fn snippet(client: Client, root: Option<&Path>) -> Result<()> {
    let cfg = Config::require()?;
    let root = root
        .map(service::canonical)
        .transpose()?
        .unwrap_or_else(|| cfg.default_root().to_owned());
    let mount = cfg.mount(&root)?;
    let entry = Entry {
        client,
        name: "agent-context".to_string(),
        file: PathBuf::new(),
        original: if client == Client::Codex {
            "[mcp_servers.agent-context]\n".to_string()
        } else {
            json!({"mcpServers":{"agent-context":{}}}).to_string()
        },
        root: Some(root),
        http: false,
    };
    print!("{}", update(&entry, &cfg, mount)?);
    Ok(())
}

struct Entry {
    file: PathBuf,
    client: Client,
    name: String,
    original: String,
    root: Option<PathBuf>,
    http: bool,
}
fn codex_home() -> Result<PathBuf> {
    let path = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or(service::user_home()?.join(".codex"));
    ensure!(path.is_absolute(), "CODEX_HOME must be absolute");
    Ok(path)
}
fn files() -> Result<Vec<(Client, PathBuf)>> {
    let home = service::user_home()?;
    let codex = codex_home()?;
    let mut paths = vec![
        (Client::Codex, codex.join("config.toml")),
        (Client::Kiro, home.join(".kiro/settings/mcp.json")),
        (Client::Kiro, home.join(".kiro/crew/mcp.json")),
        (
            Client::Antigravity,
            home.join(".gemini/config/mcp_config.json"),
        ),
    ];
    let agents = home.join(".kiro/agents");
    if agents.is_dir() {
        for p in fs::read_dir(agents)? {
            let p = p?.path();
            if p.extension().is_some_and(|v| v == "json") {
                paths.push((Client::Crew, p));
            }
        }
    }
    Ok(paths)
}

fn command_root(v: &Value) -> Result<Option<PathBuf>> {
    let args = v["args"].as_array().context("missing arguments")?;
    let mut root = v["env"]["AGENT_CONTEXT_ROOT"]
        .as_str()
        .filter(|r| !r.is_empty());
    for (i, item) in args.iter().enumerate() {
        let arg = item.as_str().context("invalid MCP arguments")?;
        if arg == "--root" {
            root = Some(
                args.get(i + 1)
                    .and_then(Value::as_str)
                    .context("missing --root path")?,
            )
        } else if let Some(s) = arg.strip_prefix("--root=") {
            root = Some(s)
        }
    }
    // Older "serve" setups can also select their vault via cwd.
    if root.is_none()
        && let Some(cwd) = v["cwd"].as_str()
        && Path::new(cwd).is_absolute()
        && Path::new(cwd).join("wiki").is_dir()
    {
        root = Some(cwd);
    }
    root.map(|s| {
        let path = Path::new(s);
        ensure!(
            path.is_absolute(),
            "client vault must be absolute, set it explicitly"
        );
        service::canonical(path)
    })
    .transpose()
}

// The optional Crew store participates only when it actually declares
// our server. Use the same filter for discovery, setup and post-write checks.
// Inspection is read-only. A relevant symlink still cannot be modified.
fn crew_source(path: &Path) -> Result<Option<String>> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(path)?;
    let names = ["agent-context", "agent-wiki"];
    let relevant = match serde_json::from_str::<Value>(&text) {
        Ok(doc) => names
            .iter()
            .any(|name| doc["mcpServers"].get(*name).is_some()),
        // Keep reporting broken declarations of our server. Ignore unrelated
        // syntax errors, including a mention of its name in another value.
        Err(_) => names.iter().any(|name| {
            text.split(&format!(r#""{name}""#))
                .skip(1)
                .any(|s| s.trim_start().starts_with(':'))
        }),
    };
    Ok(relevant.then_some(text))
}

fn entries() -> Result<Vec<Entry>> {
    let mut result = Vec::new();
    for (client, file) in files()? {
        let text = if file.ends_with(".kiro/crew/mcp.json") {
            let Some(text) = crew_source(&file)? else {
                continue;
            };
            text
        } else {
            if !file.try_exists()? {
                continue;
            }
            fs::read_to_string(&file)?
        };
        if !text.contains("agent-context") && !text.contains("agent-wiki") {
            continue;
        }
        let codex = client == Client::Codex;
        let doc: Value = if codex {
            toml_edit::de::from_str(&text)
                .map_err(|_| anyhow::anyhow!("cannot parse {}", file.display()))?
        } else {
            serde_json::from_str(&text)
                .with_context(|| format!("cannot parse {}", file.display()))?
        };
        let table = &doc[if codex { "mcp_servers" } else { "mcpServers" }];
        let mut matches = vec![];
        for name in ["agent-context", "agent-wiki"] {
            let v = &table[name];
            if !v.is_object() {
                continue;
            }
            let url = v["url"].as_str().or_else(|| v["serverUrl"].as_str());
            let http =
                url.is_some_and(|u| u.starts_with("http://127.0.0.1:") && u.ends_with("/mcp"));
            let exe = v["command"]
                .as_str()
                .and_then(|s| Path::new(s).file_name())
                .and_then(|s| s.to_str())
                .map(|s| s.strip_suffix(".exe").unwrap_or(s));
            if !http
                && !(matches!(exe, Some("agent-context" | "agent-wiki"))
                    && v["args"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|arg| arg == "serve")))
            {
                continue;
            }
            let root = if http {
                None
            } else {
                command_root(v).with_context(|| format!("check {}", file.display()))?
            };
            matches.push(Entry {
                file: file.clone(),
                client,
                name: name.to_string(),
                original: text.clone(),
                root,
                http,
            });
        }
        ensure!(
            matches.len() <= 1,
            "duplicate agent-context registrations in {}, choose one first",
            file.display()
        );
        result.extend(matches);
    }
    Ok(result)
}

fn dsh_roots(out: &mut Vec<PathBuf>) -> Result<()> {
    fn visit(value: &Value, out: &mut Vec<PathBuf>) -> Result<()> {
        match value {
            Value::Array(items) => {
                for item in items {
                    visit(item, out)?
                }
            }
            Value::Object(obj) => {
                if (value["id"] == "mcp-agent-context"
                    || matches!(
                        value["name"].as_str(),
                        Some("@zephor/dsh-agent-context" | "dsh-agent-context")
                    ))
                    && let Some(raw) = value["config"]["vaultRoot"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    ensure!(
                        Path::new(raw).is_absolute(),
                        "DSH vaultRoot must be absolute"
                    );
                    out.push(service::canonical(Path::new(raw))?);
                }
                for v in obj.values() {
                    visit(v, out)?
                }
            }
            _ => {}
        }
        Ok(())
    }
    let profiles = service::user_home()?.join(".dsh/profiles");
    if profiles.is_dir() {
        for profile in fs::read_dir(profiles)? {
            let p = profile?.path().join("cordis.patch.yml");
            if !p.try_exists()? {
                continue;
            }
            let text = fs::read_to_string(&p)?;
            if text.contains("agent-context") && text.contains("vaultRoot") {
                let obj = serde_yaml_ng::from_str(&text)
                    .map_err(|_| anyhow::anyhow!("check DSH profile {}", p.display()))?;
                visit(&obj, out)?
            }
        }
    }
    Ok(())
}
pub fn client_roots(out: &mut Vec<PathBuf>) -> Result<()> {
    for e in entries()? {
        if let Some(path) = e.root {
            out.push(path)
        }
    }
    dsh_roots(out)
}

fn update(e: &Entry, cfg: &Config, m: &Mount) -> Result<String> {
    render(e, &format!("{}/mcp", cfg.url()), &m.mcp, false)
}

fn render(e: &Entry, url: &str, mcp: &str, enable: bool) -> Result<String> {
    let auth = format!("Bearer {mcp}");
    let remove = [
        "command",
        "args",
        "env",
        "cwd",
        "env_vars",
        "type",
        "transport",
    ];
    if e.client == Client::Codex {
        let mut doc = e
            .original
            .parse::<DocumentMut>()
            .map_err(|_| anyhow::anyhow!("invalid Codex TOML"))?;
        let servers = doc
            .entry("mcp_servers")
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .context("expected mcp_servers table")?;
        let server = servers
            .entry(&e.name)
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .context("expected named MCP server")?;
        if enable && server.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
            server.insert("enabled", toml_edit::value(true));
        }
        for key in remove {
            server.remove(key);
        }
        server.insert("url", toml_edit::value(url));
        let headers = server
            .entry("http_headers")
            .or_insert(toml_edit::value(toml_edit::InlineTable::new()))
            .as_table_like_mut()
            .context("expected http_headers table")?;
        headers.insert("Authorization", toml_edit::value(auth));
        Ok(doc.to_string())
    } else {
        let mut doc: Value = serde_json::from_str(&e.original)?;
        let servers = doc
            .as_object_mut()
            .context("expected JSON object")?
            .entry("mcpServers")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("expected mcpServers object")?;
        let server = servers
            .entry(&e.name)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("expected MCP server object")?;
        if enable && server.get("disabled") == Some(&Value::Bool(true)) {
            server.insert("disabled".into(), json!(false));
        }
        for key in remove {
            server.remove(key);
        }
        let key = if e.client == Client::Antigravity {
            "serverUrl"
        } else {
            "url"
        };
        if e.client == Client::Antigravity {
            server.remove("url");
        }
        server.insert(key.into(), json!(url));
        server
            .entry("headers")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("expected headers object")?
            .insert("Authorization".into(), json!(auth));
        Ok(serde_json::to_string_pretty(&doc)? + "\n")
    }
}

// Handshake plus read-only checks; do not create artificial raw/board entries.
fn verify(cfg: &Config, m: &Mount) -> Result<()> {
    let call = |id: u8, method: &str, params: Value| -> Result<Value> {
        let reply = service::rpc(
            cfg,
            m,
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )?;
        ensure!(
            reply["id"] == id && reply["result"].is_object() && reply["result"]["isError"] != true,
            "MCP verification failed: {method}"
        );
        Ok(reply["result"].clone())
    };
    let init = call(
        1,
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"agent-context-migrate","version":service::VERSION}}),
    )?;
    ensure!(
        init["serverInfo"]["name"] == "agent-context",
        "unexpected MCP server"
    );
    service::rpc(
        cfg,
        m,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )?;
    let tools = call(2, "tools/list", json!({}))?;
    ensure!(
        tools["tools"].as_array().is_some_and(|tools| [
            "wiki_search",
            "wiki_read",
            "wiki_capture",
            "board_read",
            "board_list",
            "board_put",
            "board_edit",
            "board_delete"
        ]
        .iter()
        .all(|name| tools.iter().any(|t| t["name"] == *name))),
        "missing MCP tools"
    );
    call(3, "tools/call", json!({"name":"board_list","arguments":{}}))?;
    call(
        4,
        "tools/call",
        json!({"name":"wiki_search","arguments":{"terms":["index"],"limit":1}}),
    )?;
    Ok(())
}

#[derive(Serialize, Deserialize, Clone)]
struct Backup {
    #[serde(default)]
    created: bool,
    path: PathBuf,
    original: String,
    after: String,
    // Older snapshots have only a whole-file digest. Never assume
    // ownership of an edited node without a trusted reference.
    #[serde(default)]
    managed: Option<Managed>,
    root: PathBuf,
}
fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn read_optional(path: &Path) -> Result<Option<String>> {
    ensure!(!path.is_symlink(), "refusing a symlink: {}", path.display());
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl Backup {
    fn owns(&self, text: &str) -> bool {
        self.after == digest(text) || self.managed.as_ref().is_some_and(|m| m.matches(text))
    }
    fn undo(&self, now: Option<&str>) -> Result<Option<String>> {
        if now == self.before() || now.is_some_and(|s| digest(s) == self.after) {
            return Ok(self.before().map(str::to_owned));
        }
        let Some((managed, text)) = self.managed.as_ref().zip(now) else {
            bail!(
                "{} changed since migration; refusing to overwrite",
                self.path.display()
            )
        };
        managed
            .undo(text, &self.original)
            .map(Some)
            .with_context(|| {
                format!(
                    "{} changed since migration; refusing to overwrite",
                    self.path.display()
                )
            })
    }
    fn before(&self) -> Option<&str> {
        (!self.created).then_some(self.original.as_str())
    }
}

fn read_backup(path: &Path) -> Result<Vec<Backup>> {
    match read_optional(path)? {
        None => Ok(vec![]),
        Some(text) => Ok(serde_json::from_str(&text)?),
    }
}

fn revert(records: &[Backup], allowed: &[PathBuf]) -> Result<()> {
    let mut plans = Vec::new();
    for b in records {
        ensure!(allowed.contains(&b.path), "unexpected backup destination");
        let now = read_optional(&b.path)?;
        let target = b.undo(now.as_deref())?;
        if target != now {
            plans.push((&b.path, now, target));
        }
    }
    for (path, before, restored) in plans {
        ensure!(
            read_optional(path)? == before,
            "configuration changed during rollback"
        );
        if let Some(text) = restored {
            service::atomic(path, text.as_bytes())?
        } else {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}
fn restore(backup: &Path) -> Result<()> {
    let records = read_backup(backup)?;
    ensure!(!records.is_empty(), NO_MIGRATION);
    let allowed = files()?
        .into_iter()
        .filter(|(c, _)| *c != Client::Crew)
        .map(|(_, p)| p)
        .collect::<Vec<_>>();
    revert(&records, &allowed)?;
    fs::remove_file(backup)?;
    println!(
        "Restored {} client configurations. Reconnect clients. Vault files were not changed.",
        records.len()
    );
    Ok(())
}

// Publish the private journal before the first client mutation. Keep the
// earliest pre-install snapshot even across credential and port refreshes.
fn commit_files(
    backup: &Path,
    journal: &Path,
    mut previous: Vec<Backup>,
    changes: &[(Backup, String)],
    verify_after: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if changes.is_empty() {
        return verify_after();
    }
    let records = changes.iter().map(|(b, _)| b).collect::<Vec<_>>();
    service::atomic(journal, &serde_json::to_vec(&records)?)?;
    let mut written = 0;
    let apply = || -> Result<()> {
        for (b, new) in changes {
            ensure!(
                read_optional(&b.path)?.as_deref() == b.before(),
                "{} changed during migration",
                b.path.display()
            );
            service::atomic(&b.path, new.as_bytes())?;
            written += 1;
            ensure!(
                fs::read(&b.path)? == new.as_bytes(),
                "failed to verify {}",
                b.path.display()
            );
        }
        verify_after()?;
        for (b, _) in changes {
            if let Some(prior) = previous.iter_mut().find(|r| r.path == b.path) {
                // Rebase the original node on the *current* surroundings so a
                // later rollback also preserves edits made before rotation.
                let baseline = prior.undo(b.before())?;
                prior.created = baseline.is_none();
                prior.original = baseline.unwrap_or_default();
                prior.after = b.after.clone();
                prior.managed = b.managed.clone();
            } else {
                previous.push(b.clone())
            }
        }
        service::atomic(backup, &serde_json::to_vec(&previous)?)
    };
    if let Err(e) = apply() {
        let allowed = records.iter().map(|b| b.path.clone()).collect::<Vec<_>>();
        let applied = records[..written]
            .iter()
            .map(|b| (*b).clone())
            .collect::<Vec<_>>();
        revert(&applied, &allowed)
            .context("inspect the private migration journal before retrying")?;
        fs::remove_file(journal)?;
        return Err(e);
    }
    fs::remove_file(journal)?;
    Ok(())
}

pub fn doctor(root: Option<&Path>) -> Result<()> {
    let status = service::status(None)?;
    println!("CLI {} (service API {})", service::VERSION, service::API);
    crate::show(status.clone(), false);
    if let Some(cfg) = Config::read()? {
        if !cfg.runtime.is_file() {
            println!("Missing staged runtime. Run start to repair.");
        }
        for m in &cfg.mounts {
            if service::canonical(&m.root).as_ref().ok() != Some(&m.root) {
                println!("Missing or changed vault: {}", m.root.display());
            }
        }
        if status["running"] == true {
            if status["version"] != service::VERSION {
                println!("The CLI and the running service differ. Use restart to switch builds.");
            }
            verify(&cfg, &cfg.mounts[0])?;
            println!("MCP: handshake and read-only checks passed");
        }
    }
    run(
        Options {
            dry_run: true,
            apply: false,
            rollback: false,
            port: None,
        },
        root,
    )
}

pub fn run(opts: Options, root: Option<&Path>) -> Result<()> {
    if opts.rollback && !service::has_state(&[MIGRATION_PENDING, MIGRATION_BACKUP, SETUP_PENDING])?
    {
        bail!(NO_MIGRATION);
    }
    let _guard = if opts.apply || opts.rollback {
        Some(service::exclusive("migration.lock")?)
    } else {
        None
    };
    ensure!(
        !service::home()?.join(SETUP_PENDING).try_exists()?,
        "interrupted setup, run setup --client <clients> --rollback first"
    );
    let backup = service::home()?.join(MIGRATION_BACKUP);
    let journal = service::home()?.join(MIGRATION_PENDING);
    if journal.try_exists()? {
        if opts.rollback {
            return restore(&journal);
        }
        bail!("interrupted migration, run migrate --rollback first");
    }
    if opts.rollback {
        return restore(&backup);
    }
    let previous: Vec<Backup> = if backup.try_exists()? {
        serde_json::from_slice(&fs::read(&backup)?)?
    } else {
        Vec::new()
    };
    let config = Config::read()?;
    let mut found = if let Some(c) = &config {
        c.mounts.iter().map(|m| m.root.clone()).collect()
    } else {
        service::existing()?
    };
    let clients = entries()?;
    found.extend(clients.iter().filter_map(|e| e.root.clone()));
    dsh_roots(&mut found)?;
    let explicit = root.map(service::canonical).transpose()?;
    if let Some(p) = &explicit {
        found.push(p.clone())
    }
    found.sort();
    found.dedup();
    for p in &found {
        println!("Vault: {}", p.display());
    }
    let resolved = explicit
        .or_else(|| config.as_ref().map(|c| c.default_root().to_owned()))
        .or_else(|| {
            if found.len() == 1 {
                Some(found[0].clone())
            } else {
                None
            }
        });
    let mut plan = vec![];
    for e in clients {
        let record = previous.iter().find(|b| b.path == e.file);
        let report = |mode: &str| println!("{} [{}] {mode}", e.file.display(), e.name);
        if e.client == Client::Crew {
            report("managed agent: review in Kiro Crew");
            continue;
        }
        if e.file.is_symlink() {
            report("symlink (keep)");
            continue;
        }
        let Some(path) = &resolved else {
            report("choose --root first");
            continue;
        };
        if e.root.as_ref().is_some_and(|p| p != path) {
            report("different vault (keep)");
            continue;
        }
        if e.http {
            // Rotate only endpoints written by us whose node still matches
            // the last migration. Never take over an arbitrary local URL.
            let Some(c) = &config else {
                report("unmanaged HTTP (keep)");
                continue;
            };
            if !record.is_some_and(|b| b.root == *path && b.owns(&e.original)) {
                report("HTTP, manual or edited (keep)");
                continue;
            }
            if update(&e, c, c.mount(path)?)? == e.original {
                report("HTTP (keep)");
                continue;
            }
            report("refresh HTTP port or credential");
        } else {
            ensure!(
                record.is_none(),
                "{} changed since migration, preserve the previous backup",
                e.file.display()
            );
            report("stdio -> HTTP");
        }
        plan.push(e)
    }
    if resolved.is_none() && (!found.is_empty() || opts.apply) {
        bail!("cannot select a unique vault, choose --root explicitly");
    }
    if !opts.apply {
        println!("Preview only. Use migrate --apply to switch supported clients.");
        return Ok(());
    }
    if plan.is_empty() {
        println!("Nothing to migrate.");
        return Ok(());
    }
    let selected = resolved.context("missing vault")?;
    let (cfg, mount) = service::ensure_running(Some(&selected), opts.port, false, false)?;
    // Serialize against restarts and rotation for the entire transaction.
    let _startup = service::exclusive("startup.lock")?;
    verify(&cfg, &mount)?;
    let mut changes = Vec::new();
    for e in plan {
        let content = update(&e, &cfg, &mount)?;
        let record = Backup {
            created: false,
            path: e.file,
            original: e.original,
            after: digest(&content),
            managed: Some(Managed::new(e.client, false, &content)?),
            root: selected.clone(),
        };
        changes.push((record, content));
    }
    commit_files(&backup, &journal, previous, &changes, || {
        verify(&cfg, &mount)
    })?;
    println!(
        "Migrated {} clients. Reconnect them. Keep the service available at login with service install.",
        changes.len()
    );
    Ok(())
}
