//! Non-interactive setup. Reports contain paths and decisions only. Never
//! serialize a parsed client config, a proposed file, or a service credential.
use super::*;
use std::process::ExitCode;

#[derive(clap::Args)]
pub struct Options {
    /// Explicit targets, repeat or separate with commas. "agy" is an alias.
    #[arg(long, value_enum, value_delimiter = ',', required = true)]
    client: Vec<Client>,
    /// Inspect only (default). Does not initialize a vault or start a service.
    #[arg(long,conflicts_with_all=["apply","check","rollback"])]
    dry_run: bool,
    /// Install the runtime, start it and enable just the selected clients.
    #[arg(long,conflicts_with_all=["check","rollback"])]
    apply: bool,
    /// Verify existing bindings and perform read-only MCP checks.
    #[arg(long, conflicts_with = "rollback")]
    check: bool,
    /// Restore only the selected clients and their managed instruction files.
    #[arg(long)]
    rollback: bool,
    /// Also add a managed client instruction block (no automatic capture).
    #[arg(long, conflicts_with = "rollback")]
    rules: bool,
    /// Install instructions authorizing automatic capture, only with user consent.
    #[arg(long, conflicts_with = "rollback")]
    auto_capture: bool,
    /// First service port, 0 selects a free port once.
    #[arg(long, conflicts_with = "rollback")]
    port: Option<u16>,
    /// Machine-readable single JSON result (also the default).
    #[arg(long)]
    json: bool,
}

pub(super) const BEGIN: &str = "<!-- agent-context:begin -->";
pub(super) const END: &str = "<!-- agent-context:end -->";
const TEMPLATE: &str = include_str!("../../templates/agent-context.md");

struct Target {
    client: Client,
    path: PathBuf,
    rules: bool,
    optional: bool,
}
fn targets(clients: &[Client]) -> Result<Vec<Target>> {
    let home = service::user_home()?;
    let mut out = Vec::new();
    for (client, path) in files()? {
        if client == Client::Crew || !clients.contains(&client) {
            continue;
        }
        let optional = path == home.join(".kiro/crew/mcp.json");
        out.push(Target {
            client,
            path,
            rules: false,
            optional,
        });
        if optional {
            continue;
        }
        let path = match client {
            Client::Codex => codex_home()?.join("AGENTS.md"),
            Client::Kiro => home.join(".kiro/steering/agent-context.md"),
            Client::Antigravity => home.join(".gemini/config/rules/agent-context.md"),
            Client::Crew => unreachable!(),
        };
        out.push(Target {
            client,
            path,
            rules: true,
            optional: false,
        });
    }
    Ok(out)
}

// Expected conflicts get stable codes and specific next actions. Never echo
// parser errors: config snippets can include credentials for unrelated tools.
#[derive(Debug)]
struct Problem(&'static str, &'static str, Option<PathBuf>);
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Problem {}
fn problem(code: &'static str, next: &'static str, path: &Path) -> anyhow::Error {
    Problem(code, next, Some(path.to_owned())).into()
}
fn read(target: &Target) -> Result<Option<String>> {
    let path = &target.path;
    let content = if target.optional {
        crew_source(path)
    } else {
        read_optional(path)
    };
    if path.is_symlink() && !matches!(content, Ok(None)) {
        return Err(problem("symlink", "configure_link_target_manually", path));
    }
    content.map_err(|_| problem("config_unreadable", "check_path_and_permissions", path))
}

// The build checkout may use CRLF even when the client file uses LF.
// Normalize the embedded template before adopting the destination's endings.
fn rule_block(source: &str, auto: bool, newline: &str) -> Result<String> {
    let source = source.replace("\r\n", "\n");
    let template = if auto {
        source
    } else {
        let (first, _) = source
            .split_once("## 自动沉淀")
            .context("invalid embedded template")?;
        let (_, last) = source
            .split_once("- 写入前 wiki_search")
            .context("invalid embedded template")?;
        format!(
            "{first}## 记录知识\n- 仅在用户明确要求记录时使用 wiki_capture。\n- 写入前 wiki_search{last}"
        )
    };
    Ok(format!("{BEGIN}\n{}\n{END}", template.trim_end()).replace('\n', newline))
}

fn instructions(target: &Target, old: &str, auto: bool, owned: bool) -> Result<Option<String>> {
    let start = old.find(BEGIN);
    let end = old.find(END);
    if start.is_none()
        && end.is_none()
        && !old.trim().is_empty()
        && (target.client != Client::Codex
            || old
                .lines()
                .any(|l| l.trim().eq_ignore_ascii_case("# agent-context")))
    {
        // Never silently duplicate or adopt the user's own standing rules.
        return Ok(None);
    }
    let newline = if old.contains("\r\n") { "\r\n" } else { "\n" };
    let block = rule_block(TEMPLATE, auto, newline)?;
    match (start, end) {
        (None, None) => {
            let mut text = old.to_owned();
            if text.is_empty() && target.client == Client::Antigravity {
                text.push_str("---\ntrigger: always_on\n---\n")
            }
            if !text.is_empty() && !text.ends_with('\n') {
                text.push_str(newline)
            }
            text.push_str(&block);
            text.push_str(newline);
            Ok(Some(text))
        }
        (Some(a), Some(b))
            if a < b && old.matches(BEGIN).count() == 1 && old.matches(END).count() == 1 =>
        {
            let end = b + END.len();
            if old[a..end] == block {
                return Ok(Some(old.to_owned()));
            }
            if !owned {
                return Err(problem(
                    "rules_modified",
                    "review_managed_block",
                    &target.path,
                ));
            }
            Ok(Some(format!("{}{}{}", &old[..a], block, &old[end..])))
        }
        _ => Err(problem(
            "rules_conflict",
            "review_managed_block",
            &target.path,
        )),
    }
}

struct Binding<'a> {
    root: &'a Path,
    url: &'a str,
    token: &'a str,
}
fn client_content(
    target: &Target,
    old: &str,
    binding: &Binding<'_>,
    owned: bool,
) -> Result<(&'static str, Option<String>)> {
    let codex = target.client == Client::Codex;
    let invalid = || problem("invalid_config", "repair_client_config", &target.path);
    let conflict = || {
        problem(
            "registration_conflict",
            "review_existing_registration",
            &target.path,
        )
    };
    let input = if !codex && old.trim().is_empty() {
        "{}"
    } else {
        old
    };
    let doc: Value = if codex {
        toml_edit::de::from_str(input).map_err(|_| invalid())?
    } else {
        serde_json::from_str(input).map_err(|_| invalid())?
    };
    let table_key = if codex { "mcp_servers" } else { "mcpServers" };
    if !doc.is_object() || doc.get(table_key).is_some_and(|t| !t.is_object()) {
        return Err(invalid());
    }
    let table = &doc[table_key];
    let name = match (table.get("agent-context"), table.get("agent-wiki")) {
        (Some(_), Some(_)) => return Err(conflict()),
        (None, Some(_)) => "agent-wiki",
        (None, None) if target.optional => return Ok(("absent", None)),
        _ => "agent-context",
    };
    let mut action = "register";
    if let Some(current) = table.get(name) {
        if !current.is_object() {
            return Err(invalid());
        }
        let disabled = if codex {
            current["enabled"] == false
        } else {
            current["disabled"] == true
        };
        // Antigravity accepts "url" as an alias. Preserve a working manual
        // registration; render() always uses "serverUrl" when writing one.
        let endpoint = match (current.get("url"), current.get("serverUrl")) {
            (Some(url), None) => Some(url),
            (None, Some(url)) if target.client == Client::Antigravity => Some(url),
            (None, None) => None,
            _ => return Err(conflict()),
        };
        if let Some(url) = endpoint {
            if current.get("command").is_some() {
                return Err(conflict());
            }
            let headers = if codex { "http_headers" } else { "headers" };
            let matches = !binding.token.is_empty()
                && url == binding.url
                && current[headers]["Authorization"] == format!("Bearer {}", binding.token);
            let stale_stdio = ["type", "transport"].iter().any(|k| current[*k] == "stdio");
            if matches && !disabled && !stale_stdio {
                return Ok(("ready", None));
            }
            if !matches && !owned {
                return Err(conflict());
            }
            action = if disabled { "enable" } else { "refresh" };
        } else {
            let exe = current["command"]
                .as_str()
                .and_then(|p| Path::new(p).file_name())
                .and_then(|s| s.to_str());
            if !matches!(
                exe,
                Some("agent-context" | "agent-context.exe" | "agent-wiki" | "agent-wiki.exe")
            ) || !current["args"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "serve"))
            {
                return Err(conflict());
            }
            let old_root = command_root(current)
                .map_err(|_| problem("invalid_vault", "repair_old_vault_path", &target.path))?;
            if old_root.as_deref().is_some_and(|r| r != binding.root) {
                return Err(problem(
                    "vault_mismatch",
                    "select_the_configured_vault",
                    &target.path,
                ));
            }
            action = if disabled {
                "migrate_and_enable"
            } else {
                "migrate"
            };
        }
    }
    let entry = Entry {
        client: target.client,
        file: target.path.clone(),
        name: name.into(),
        root: None,
        original: input.into(),
        http: false,
    };
    let content = render(&entry, binding.url, binding.token, true).map_err(|_| invalid())?;
    Ok((action, Some(content)))
}

struct Plan {
    actions: Vec<Value>,
    changes: Vec<(Backup, String)>,
}

fn plan(
    opts: &Options,
    targets: &[Target],
    previous: &[Backup],
    binding: &Binding<'_>,
) -> Result<Plan> {
    let mut plan = Plan {
        actions: vec![],
        changes: vec![],
    };
    for t in targets {
        if t.rules && !(opts.rules || opts.auto_capture) {
            continue;
        }
        let original = read(t)?;
        let old = original.as_deref().unwrap_or_default();
        let prior = previous.iter().find(|r| r.path == t.path);
        let owned = prior.is_some_and(|r| r.owns(old) && r.root == binding.root);
        let (action, new) = if t.rules {
            match instructions(t, old, opts.auto_capture, owned)? {
                None => ("unmanaged_rules_kept", None),
                Some(content) if content == old => ("ready", None),
                Some(content) => ("write_rules", Some(content)),
            }
        } else {
            client_content(t, old, binding, owned)?
        };
        if action == "absent" {
            continue;
        }
        plan.actions.push(json!({"client":t.client,"path":t.path,"kind":if t.rules{"rules"}else{"mcp"},"action":action}));
        if let Some(text) = new {
            if prior.is_some() && !owned {
                return Err(problem("config_modified", "review_changed_file", &t.path));
            }
            plan.changes.push((
                Backup {
                    path: t.path.clone(),
                    created: original.is_none(),
                    original: original.unwrap_or_default(),
                    root: binding.root.to_owned(),
                    after: digest(&text),
                    managed: Some(Managed::new(t.client, t.rules, &text)?),
                },
                text,
            ));
        }
    }
    Ok(plan)
}

fn rollback(targets: &[Target], path: &Path, interrupted: bool) -> Result<Value> {
    let allowed = targets.iter().map(|t| t.path.clone()).collect::<Vec<_>>();
    let (ours, others): (Vec<_>, Vec<_>) = read_backup(path)?
        .into_iter()
        .partition(|r| allowed.contains(&r.path));
    if interrupted && !others.is_empty() {
        return Err(problem(
            "incomplete_transaction",
            "rollback_all_original_targets",
            path,
        ));
    }
    revert(&ours, &allowed)
        .map_err(|_| problem("rollback_conflict", "review_modified_files", path))?;
    if !ours.is_empty() {
        if others.is_empty() {
            fs::remove_file(path)?
        } else {
            service::atomic(path, &serde_json::to_vec(&others)?)?;
        }
    }
    Ok(rollback_report(&ours))
}

fn rollback_report(ours: &[Backup]) -> Value {
    json!({
        "ok":true, "mode":"rollback", "changed":!ours.is_empty(),
        "restored":ours.iter().map(|r|&r.path).collect::<Vec<_>>(),
        "next":if ours.is_empty(){"none"}else{"reload_clients"}
    })
}

fn resolve(root: Option<&Path>, cfg: Option<&Config>) -> Result<(PathBuf, bool)> {
    if let Some(p) = root {
        let root = service::canonical(p)
            .map_err(|_| problem("invalid_vault", "select_existing_vault_or_run_init", p))?;
        if cfg.is_some_and(|c| c.mount(&root).is_err()) {
            return Err(problem(
                "unregistered_vault",
                "register_explicit_additional_vault",
                &root,
            ));
        }
        return Ok((root, false));
    }
    if let Some(c) = cfg {
        service::check_current(c)
            .map_err(|_| Problem("multiple_vaults", "choose_root_with_doctor", None))?;
        let p = c.default_root();
        if service::canonical(p).as_deref().ok() != Some(p) {
            return Err(problem("invalid_vault", "repair_primary_vault", p));
        }
        return Ok((p.to_owned(), false));
    }
    let mut paths = service::discover().map_err(|_| {
        Problem(
            "discovery_failed",
            "review_legacy_config_or_specify_root",
            None,
        )
    })?;
    match paths.len() {
        0 => Ok((service::managed()?, true)),
        1 => Ok((paths.pop().unwrap(), false)),
        _ => Err(Problem("multiple_vaults", "choose_root_with_doctor", None).into()),
    }
}

fn run(opts: Options, root: Option<&Path>) -> Result<Value> {
    let targets = targets(&opts.client)?;
    if opts.rollback && !service::has_state(&[SETUP_PENDING, SETUP_BACKUP])? {
        return Ok(rollback_report(&[]));
    }
    let _guard = if opts.apply || opts.rollback {
        Some(service::exclusive("migration.lock")?)
    } else {
        None
    };
    let home = service::home()?;
    let backup = home.join(SETUP_BACKUP);
    let pending = home.join(SETUP_PENDING);
    let interrupted = pending.try_exists()?;
    if opts.rollback {
        return rollback(
            &targets,
            if interrupted { &pending } else { &backup },
            interrupted,
        );
    }
    if interrupted || home.join(MIGRATION_PENDING).try_exists()? {
        return Err(problem(
            "incomplete_transaction",
            "recover_previous_transaction",
            &home,
        ));
    }
    let previous = read_backup(&backup)?;
    let cfg = Config::read()?;
    let (selected, create) = resolve(root, cfg.as_ref())?;
    let port = cfg.as_ref().map_or(opts.port.unwrap_or(7420), |c| c.port);
    if opts.port.is_some_and(|p| p != 0 && p != port) {
        return Err(Problem("port_mismatch", "reuse_configured_port", None).into());
    }
    let token = cfg
        .as_ref()
        .map(|c| c.mount(&selected))
        .transpose()?
        .map(|m| m.mcp.as_str());
    let url = format!("http://127.0.0.1:{port}/mcp");
    let preview = plan(
        &opts,
        &targets,
        &previous,
        &Binding {
            root: &selected,
            url: &url,
            token: token.unwrap_or(""),
        },
    )?;
    let status =
        service::status(None).map_err(|_| Problem("service_unavailable", "run_doctor", None))?;
    let review_rules = preview
        .actions
        .iter()
        .any(|a| a["action"] == "unmanaged_rules_kept");
    let mut report = json!({
        "vault_info":if create {Value::Null}else{service::counts(&selected)?},
        "rules_review_required":review_rules,
        "verification_scope":"service_and_local_files",
        "ok":true,"mode":if opts.apply{"apply"}else if opts.check{"check"}else{"preview"},
        "vault":selected,"create_vault":create,"service":status,"port":port,
        "actions":preview.actions,"changed":false,"would_change":!preview.changes.is_empty()||status["running"]!=true,
        "verified":false,"client_reload_required":false,"next":"apply",
    });
    if opts.check {
        if status["running"] != true || !preview.changes.is_empty() {
            report["ok"] = json!(false);
            report["code"] = json!(if status["running"] != true {
                "service_stopped"
            } else {
                "configuration_required"
            });
            return Ok(report);
        }
        let cfg = cfg.context("no service")?;
        verify(&cfg, cfg.mount(&selected)?).map_err(|_| {
            Problem(
                "verification_failed",
                "check_service_and_tool_versions",
                None,
            )
        })?;
        report["verified"] = json!(true);
        report["next"] = json!(if review_rules { "review_rules" } else { "none" });
        return Ok(report);
    }
    if !opts.apply {
        return Ok(report);
    }
    let (cfg, mount) = service::ensure_running(
        if create { None } else { Some(&selected) },
        opts.port,
        true,
        false,
    )
    .map_err(|err| {
        if err.chain().any(|e| {
            e.downcast_ref::<std::io::Error>()
                .is_some_and(|v| v.kind() == std::io::ErrorKind::AddrInUse)
        }) {
            Problem("port_occupied", "choose_another_port", None)
        } else {
            Problem("start_failed", "run_doctor", None)
        }
    })?;
    let _startup = service::exclusive("startup.lock")?;
    let current = service::status(None)?;
    if !create && mount.root != selected || create && service::canonical(&selected)? != mount.root {
        return Err(Problem("vault_changed", "preview_again", None).into());
    }
    verify(&cfg, &mount).map_err(|_| {
        Problem(
            "verification_failed",
            "check_service_and_tool_versions",
            None,
        )
    })?;
    let url = format!("{}/mcp", cfg.url());
    let actual = plan(
        &opts,
        &targets,
        &previous,
        &Binding {
            root: &mount.root,
            url: &url,
            token: &mount.mcp,
        },
    )?;
    if actual.actions != preview.actions
        || !preview
            .changes
            .iter()
            .zip(&actual.changes)
            .all(|((a, _), (b, _))| a.before() == b.before())
    {
        return Err(Problem("config_changed", "preview_again", None).into());
    }
    commit_files(&backup, &pending, previous, &actual.changes, || {
        // Re-read each persisted binding instead of treating successful
        // file writes or an HTTP handshake alone as completed setup.
        for t in targets.iter().filter(|t| !t.rules) {
            let text = read(t)?.unwrap_or_default();
            let (state, _) = client_content(
                t,
                &text,
                &Binding {
                    root: &mount.root,
                    url: &url,
                    token: &mount.mcp,
                },
                false,
            )?;
            ensure!(
                state == "ready" || (state == "absent" && t.optional),
                "client is not ready"
            );
        }
        verify(&cfg, &mount)
    })
    .map_err(|_| problem("write_failed", "check_permissions_and_recovery", &home))?;
    let edited = !actual.changes.is_empty();
    report["vault_info"] = service::counts(&mount.root)?;
    report["vault"] = json!(mount.root);
    report["port"] = json!(cfg.port);
    report["changed"] = json!(edited || status["running"] != true);
    report["service"] = current;
    report["verified"] = json!(true);
    report["client_reload_required"] = json!(edited);
    report["next"] = json!(if edited {
        "reload_clients"
    } else if review_rules {
        "review_rules"
    } else {
        "none"
    });
    Ok(report)
}

fn inspect(root: Option<&Path>) -> Result<Value> {
    let status = service::status(None)?;
    let mut found = if let Some(c) = Config::read()? {
        c.mounts.into_iter().map(|m| m.root).collect()
    } else {
        service::existing()?
    };
    if let Some(p) = service::current_vault()? {
        found.push(p)
    }
    let clients = entries()?;
    found.extend(clients.iter().filter_map(|e| e.root.clone()));
    dsh_roots(&mut found)?;
    found.sort();
    found.dedup();
    let mut verified = false;
    if status["running"] == true {
        let cfg = Config::require()?;
        let path = root
            .map(service::canonical)
            .transpose()?
            .unwrap_or_else(|| cfg.default_root().to_owned());
        verify(&cfg, cfg.mount(&path)?).map_err(|_| {
            Problem(
                "verification_failed",
                "check_service_and_tool_versions",
                None,
            )
        })?;
        verified = true;
    }
    let vault_info = found
        .iter()
        .map(|p| service::counts(p).unwrap_or_else(|_| json!({"root":p,"unavailable":true})))
        .collect::<Vec<_>>();
    let entries = clients
        .into_iter()
        .map(|e| {
            json!({
                "client":e.client,"path":e.file,"transport":if e.http{"http"}else{"stdio"},
                "managed_by_crew":e.client==Client::Crew
            })
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"ok":true,"mode":"doctor","verified":verified,"service":status,"vaults":found,"vault_info":vault_info,"entries":entries,
        "supported_clients":["codex","kiro","antigravity"],"next":if verified{"check_clients"}else{"setup"}}),
    )
}

pub fn report(options: Option<Options>, root: Option<&Path>) -> ExitCode {
    let result = match options {
        Some(o) => run(o, root),
        None => inspect(root),
    };
    let mut data = match result {
        Ok(v) => v,
        Err(e) => {
            let fallback = Problem("setup_failed", "inspect_local_configuration", None);
            let Problem(code, next, path) = e.downcast_ref::<Problem>().unwrap_or(&fallback);
            json!({"ok":false,"code":code,"next":next,"path":path})
        }
    };
    add_version_hints(&mut data);
    data["schema"] = json!(1);
    data["cli_version"] = json!(service::VERSION);
    println!("{data}");
    if data["ok"] == true {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    }
}

fn add_version_hints(data: &mut Value) {
    if !data["service"].is_object() {
        return;
    }
    for key in ["runtime_version", "compatible", "upgrade_available"] {
        data[key] = data["service"][key].clone();
    }
    // Never hide a pending installation, client reload, rule review or error.
    if data["ok"] == true
        && data["upgrade_available"] == true
        && matches!(data["next"].as_str(), Some("none" | "check_clients"))
    {
        data["next"] = json!("restart_to_activate");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_rules_are_independent_of_checkout_line_endings() {
        let lf = TEMPLATE.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        for auto in [true, false] {
            let expected = rule_block(&lf, auto, "\n").unwrap();
            assert_eq!(rule_block(&crlf, auto, "\n").unwrap(), expected);
            for input in [&lf, &crlf] {
                assert_eq!(
                    rule_block(input, auto, "\r\n").unwrap(),
                    expected.replace('\n', "\r\n")
                );
            }
        }
    }

    #[test]
    fn upgrade_hint_respects_pending_agent_actions() {
        for (ok, next, expected) in [
            (true, "apply", "apply"),
            (true, "reload_clients", "reload_clients"),
            (true, "review_rules", "review_rules"),
            (true, "none", "restart_to_activate"),
            (true, "check_clients", "restart_to_activate"),
            (false, "apply", "apply"),
            (false, "none", "none"),
        ] {
            let mut data = json!({
                "ok":ok, "next":next,
                "service":{"runtime_version":"0.1.0","compatible":true,
                    "upgrade_available":true, "next":"restart_to_activate"}
            });
            add_version_hints(&mut data);
            assert_eq!(data["next"], expected);
            assert_eq!(data["service"]["next"], "restart_to_activate");
            assert_eq!(data["upgrade_available"], true);
            assert_eq!(data["compatible"], true);
            assert_eq!(data["runtime_version"], "0.1.0");
        }
    }
}
