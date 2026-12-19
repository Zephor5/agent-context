mod maintainer;
mod migrate;
mod service;
use agent_context::{
    Vault, assets,
    board::{Board, Edit, Expected},
    lint, mcp, reading, search,
    vault::RawRecord,
};
use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use service::Config;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "agent-context",
    version,
    about = "Shared context across agent tools and sessions: a maintained Markdown wiki and a machine-local blackboard."
)]
struct Cli {
    /// Vault directory (or set AGENT_CONTEXT_ROOT)
    #[arg(long, global = true, env = "AGENT_CONTEXT_ROOT")]
    root: Option<PathBuf>,
    /// ID from maintainer begin, passed through the whole operation
    #[arg(long, global = true, env = "AGENT_CONTEXT_MAINTAINER")]
    maintainer: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Configure and verify selected clients without exposing MCP credentials
    Setup(migrate::setup::Options),
    /// Start or attach to the per-user service
    Start {
        #[arg(long)]
        port: Option<u16>,
        /// Register an explicit additional vault without changing the default
        #[arg(long)]
        add_vault: bool,
        /// Bootstrap an empty managed vault only when no existing vault is found
        #[arg(long)]
        init_if_missing: bool,
        #[arg(long)]
        json: bool,
        /// Private output for the DSH host. Never log or paste the result.
        #[arg(long, requires = "json")]
        credentials: bool,
    },
    /// Show the live service and registered roots
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Drain in-flight requests and release the listener
    Stop,
    /// Switch to this CLI build or restore the previous runtime
    Restart {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long,conflicts_with_all=["port","rotate_credentials"])]
        rollback: bool,
        #[arg(long)]
        rotate_credentials: bool,
    },
    #[command(hide = true)]
    Daemon,
    #[command(hide = true)]
    Login { directory: PathBuf },
    /// Machine-readable transport compatibility information
    Capabilities {
        #[arg(long)]
        json: bool,
    },
    /// Manage per-user login startup
    Service {
        #[command(subcommand)]
        action: service::startup::Action,
    },
    /// Print one private HTTP configuration snippet, including its MCP token
    ClientConfig {
        #[arg(value_enum)]
        client: migrate::Client,
    },
    /// Inspect the service, vaults and remaining stdio registrations
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Preview, apply or roll back migration of supported client settings
    Migrate(migrate::Options),
    /// Create a new vault from the template and initialise its git repository
    Init { dir: PathBuf },
    /// Compatibility stdio MCP server, forwarding when a shared service is configured
    Serve,
    /// Open the local blackboard and Wiki in your browser (remembers this vault)
    Web {
        /// Serve the same Web API over stdin/stdout for local application integrations
        #[arg(long, conflicts_with = "port")]
        stdio: bool,
        /// Listen on this loopback port; 0 chooses an available port
        #[arg(long)]
        port: Option<u16>,
        /// Print the URL without opening a browser
        #[arg(long)]
        no_open: bool,
    },
    /// Begin, inspect, recover or release the single local maintainer (always JSON)
    Maintainer {
        #[command(subcommand)]
        action: maintainer::Action,
        #[arg(long, global = true)]
        json: bool,
    },
    /// List raw records not yet compiled, and remember them as the current batch
    Pending {
        /// Inspect the backlog without starting or replacing a maintenance session
        #[arg(long, alias = "dry-run")]
        peek: bool,
        #[arg(long)]
        json: bool,
    },
    /// Commit vault changes and append a line to log.md
    Commit {
        #[arg(short, long)]
        message: String,
        /// Also mark the batch from the last `pending` as compiled and commit those raw files
        #[arg(long)]
        compile: bool,
        #[arg(long)]
        json: bool,
    },
    /// Structural checks: broken links, orphan pages, index gaps, malformed raw headers
    Lint {
        #[arg(long)]
        json: bool,
    },
    /// Print a built-in prompt
    Prompt {
        #[arg(value_enum)]
        name: PromptName,
    },
    /// Read-only knowledge search and Markdown views
    Wiki {
        #[command(subcommand)]
        cmd: WikiCmd,
    },
    /// The machine-local blackboard under board/
    Board {
        #[command(subcommand)]
        cmd: BoardCmd,
    },
}

#[derive(Subcommand)]
enum WikiCmd {
    /// Search pages and uncompiled notes
    Search {
        #[arg(required = true)]
        terms: Vec<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Also search archived raw sources
        #[arg(long)]
        include_compiled: bool,
        /// Return all previews instead of compacting hits after the first three
        #[arg(long, value_enum, default_value = "compact")]
        detail: search::Detail,
    },
    /// Read the original, an outline, an exact heading or a focused excerpt
    Read {
        path: String,
        #[arg(long, value_enum)]
        mode: Option<reading::Mode>,
        #[arg(long)]
        section: Option<String>,
        /// Repeat for each term. Implies --mode auto.
        #[arg(long = "term")]
        terms: Vec<String>,
        #[arg(long)]
        if_revision: Option<String>,
    },
}

#[derive(clap::Args)]
struct Check {
    /// Copy the opaque revision from the entry you reviewed
    #[arg(long)]
    expect_revision: Option<String>,
    /// Check the legacy numeric version (0 for create only)
    #[arg(long)]
    expect_version: Option<u64>,
}
impl Check {
    fn expected(&self) -> Expected<'_> {
        Expected {
            version: self.expect_version,
            revision: self.expect_revision.as_deref(),
        }
    }
}

#[derive(Subcommand)]
enum BoardCmd {
    /// List entries, newest first. Use --snapshot to obtain a list revision.
    List {
        query: Vec<String>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        snapshot: bool,
        #[arg(long)]
        if_revision: Option<String>,
    },
    /// Print one entry or one section, optionally only when changed
    Read {
        key: String,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        if_revision: Option<String>,
    },
    /// Read value from stdin unless --value is given. Overwrites require a check.
    Put {
        key: String,
        #[arg(long)]
        value: Option<String>,
        #[command(flatten)]
        check: Check,
    },
    /// Replace unique text or the direct body of a Markdown section
    Edit {
        key: String,
        #[arg(long, required_unless_present = "section", conflicts_with = "section")]
        old: Option<String>,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        new: String,
        #[command(flatten)]
        check: Check,
    },
    /// Delete a reviewed entry with --expect-revision or --expect-version
    Delete {
        key: String,
        #[command(flatten)]
        check: Check,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum PromptName {
    Maintainer,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("agent-context: {e:#}");
            ExitCode::from(2)
        }
    }
}

/// `--root` / `AGENT_CONTEXT_ROOT`, then the current vault, then the shared default.
fn open(root: Option<&Path>) -> Result<Vault> {
    if let Some(root) = root {
        return Vault::open(root);
    }
    let cwd = std::env::current_dir()?;
    if let Ok(v) = Vault::open(&cwd) {
        return Ok(v);
    }
    if let Some(c) = Config::read()? {
        return Vault::open(c.default_root());
    }
    anyhow::bail!(
        "no vault given: pass --root <dir>, set AGENT_CONTEXT_ROOT, or run inside a vault"
    )
}

fn run() -> Result<ExitCode> {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) if err.use_stderr() && std::env::args_os().any(|a| a == "--json") => {
            println!(
                "{}",
                serde_json::json!({"ok":false,"schema":1,"code":"invalid_arguments","next":"show_command_help"})
            );
            return Ok(ExitCode::from(2));
        }
        Err(err) => err.exit(),
    };
    let maintenance_json = matches!(
        cli.cmd,
        Cmd::Maintainer { .. } | Cmd::Pending { json: true, .. } | Cmd::Commit { json: true, .. }
    );
    let result = dispatch(cli);
    if maintenance_json && let Err(e) = &result {
        println!("{}", maintainer::error_json(e));
    }
    result
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    let root = cli.root.as_deref();
    match cli.cmd {
        Cmd::Init { dir } => {
            let (vault, warning) = Vault::init(&dir)?;
            println!("created vault at {}", vault.root().display());
            if let Some(w) = warning {
                eprintln!("warning: {w}");
            }
        }
        Cmd::Capabilities { .. } => println!(
            "{}",
            serde_json::json!({"name":"agent-context","api":service::API,"version":service::VERSION,"streamableHttp":true,"setup":{"schema":1,"clients":["codex","kiro","antigravity"],"modes":["preview","apply","check","rollback"]}})
        ),
        Cmd::Daemon => service::daemon()?,
        Cmd::Login { directory } => service::startup::login(&directory)?,
        Cmd::Start {
            port,
            add_vault,
            init_if_missing,
            json,
            credentials,
        } => {
            anyhow::ensure!(
                !add_vault || root.is_some(),
                "--add-vault requires an explicit --root or AGENT_CONTEXT_ROOT"
            );
            let (_, mount) = service::ensure_running(root, port, init_if_missing, add_vault)?;
            show(service::status(credentials.then_some(&mount))?, json);
        }
        Cmd::Status { json } => show(service::status(None)?, json),
        Cmd::Stop => service::stop()?,
        Cmd::Restart {
            port,
            rollback,
            rotate_credentials,
        } => {
            service::restart(port, rollback, rotate_credentials)?;
            show(service::status(None)?, false);
        }
        Cmd::Service { action } => return service::startup::run(action, root),
        Cmd::ClientConfig { client } => migrate::snippet(client, root)?,
        Cmd::Doctor { json: false } => migrate::doctor(root)?,
        Cmd::Doctor { json: true } => return Ok(migrate::setup::report(None, root)),
        Cmd::Setup(opts) => return Ok(migrate::setup::report(Some(opts), root)),
        Cmd::Migrate(opts) => migrate::run(opts, root)?,
        Cmd::Serve | Cmd::Web { stdio: true, .. } => {
            let web = matches!(cli.cmd, Cmd::Web { .. });
            let vault = if web && root.is_none() && Config::read()?.is_none() {
                agent_context::web::open_vault(root)?
            } else {
                open(root)?
            };
            if Config::read()?.is_some() {
                // Old explicitly configured roots remain isolated behind their own credentials.
                let (cfg, m) =
                    service::ensure_running(Some(vault.root()), None, false, root.is_some())?;
                service::bridge(&cfg, &m, web)?;
            } else if web {
                agent_context::web::serve_stdio(vault)?;
            } else {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(mcp::serve(vault))?;
            }
        }
        Cmd::Web { port, no_open, .. } => service::web(root, port, !no_open)?,
        Cmd::Maintainer { action, .. } => maintainer::run(action, root, cli.maintainer.as_deref())?,
        Cmd::Pending { json, peek } => {
            let vault = open(root)?;
            let records = if peek {
                vault.peek()?
            } else {
                maintainer::pending(&vault, cli.maintainer.as_deref())?
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&records)?);
            } else {
                print_pending(&records);
            }
        }
        Cmd::Commit {
            message,
            compile,
            json,
        } => {
            let outcome =
                maintainer::commit(&open(root)?, cli.maintainer.as_deref(), &message, compile)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else if let Some(c) = &outcome.commit {
                println!("committed {c} (raw compiled: {})", outcome.raw_compiled);
            } else {
                println!("nothing to commit");
            }
        }
        Cmd::Lint { json } => {
            let report = lint::lint(&open(root)?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_lint(&report);
            }
            if !report.ok {
                return Ok(ExitCode::from(1));
            }
        }
        Cmd::Prompt { name } => match name {
            PromptName::Maintainer => print!("{}", assets::MAINTAINER_PROMPT),
        },
        Cmd::Wiki { cmd } => {
            let vault = open(root)?;
            match cmd {
                WikiCmd::Search {
                    terms,
                    limit,
                    include_compiled,
                    detail,
                } => {
                    let hits =
                        search::search_with_history(&vault, &terms, limit, include_compiled)?;
                    println!("{}", search::results_json(&hits, detail)?);
                }
                WikiCmd::Read {
                    path,
                    mode,
                    section,
                    terms,
                    if_revision,
                } => print!(
                    "{}",
                    reading::read(
                        &vault,
                        &path,
                        mode,
                        section.as_deref(),
                        &terms,
                        if_revision.as_deref()
                    )?
                ),
            }
        }
        Cmd::Board { cmd } => {
            let vault = open(root)?;
            run_board(&Board::new(&vault), cmd)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_board(board: &Board, cmd: BoardCmd) -> Result<()> {
    match cmd {
        BoardCmd::List {
            query,
            json,
            snapshot,
            if_revision,
        } => {
            let q = query.join(" ");
            let snap = board.snapshot(Some(&q), if_revision.as_deref())?;
            if json {
                if snapshot || if_revision.is_some() {
                    println!("{}", serde_json::to_string(&snap)?);
                } else {
                    println!("{}", serde_json::to_string(&snap.entries)?);
                }
            } else {
                if snapshot || if_revision.is_some() {
                    println!("revision {}", snap.revision)
                }
                match snap.entries {
                    None => println!("unchanged"),
                    Some(rows) if rows.is_empty() => println!("board is empty"),
                    Some(rows) => {
                        for row in rows {
                            println!(
                                "{}  {}  v{}  {}  {}",
                                row.updated_at, row.key, row.version, row.revision, row.summary
                            )
                        }
                    }
                }
            }
        }
        BoardCmd::Read {
            key,
            json,
            section,
            if_revision,
        } => {
            let item = board.view(&key, section.as_deref(), if_revision.as_deref())?;
            if json {
                println!("{}", serde_json::to_string(&item)?)
            } else if item.unchanged {
                println!("unchanged {}", item.revision)
            } else {
                println!(
                    "{}  (version {}, revision {}, updated {})\n\n{}",
                    item.key,
                    item.version,
                    item.revision,
                    item.updated_at.unwrap_or_default(),
                    item.value.unwrap_or_default()
                )
            }
        }
        BoardCmd::Put { key, value, check } => {
            let mut text = String::new();
            if let Some(v) = value {
                text = v
            } else {
                std::io::stdin().read_to_string(&mut text)?;
            }
            let w = board.put_checked(&key, &text, check.expected())?;
            println!(
                "{} -> version {}, revision {}",
                w.key, w.version, w.revision
            );
        }
        BoardCmd::Edit {
            key,
            old,
            new,
            section,
            check,
        } => {
            let target = match (old.as_deref(), section.as_deref()) {
                (Some(text), None) => Edit::Text(text),
                (None, Some(title)) => Edit::Section(title),
                _ => anyhow::bail!("supply exactly one of --old or --section"),
            };
            let w = board.edit_checked(&key, target, &new, check.expected())?;
            println!(
                "{} -> version {}, revision {}",
                w.key, w.version, w.revision
            );
        }
        BoardCmd::Delete { key, check } => {
            let deleted = board.delete_if(&key, check.expected())?;
            if deleted.deleted {
                println!("deleted {}", deleted.key)
            } else {
                println!("no entry {}", deleted.key)
            }
        }
    }
    Ok(())
}

fn print_pending(records: &[RawRecord]) {
    if records.is_empty() {
        println!("no pending raw records");
        return;
    }
    for r in records {
        println!(
            "{}  [{}] {}",
            r.path,
            r.kind.as_deref().unwrap_or("?"),
            r.title.as_deref().unwrap_or("(untitled)")
        );
    }
    println!("{} pending", records.len());
}

fn print_lint(r: &lint::Report) {
    if r.ok {
        println!("ok: no structural issues");
        return;
    }
    for l in &r.broken_links {
        println!("broken link   {} -> [[{}]]", l.page, l.target);
    }
    for p in &r.orphans {
        println!("orphan page   {p}");
    }
    for p in &r.missing_from_index {
        println!("not in index  {p}");
    }
    for i in &r.invalid_raw {
        println!("invalid raw   {}: {}", i.path, i.problem);
    }
    println!("{} issue(s)", r.issue_count());
}

fn show(data: serde_json::Value, json: bool) {
    if json {
        println!("{data}");
        return;
    }
    if data["running"] == true {
        println!(
            "agent-context {} (API {}, pid {}, {} connections, {} requests) {}",
            data["version"].as_str().unwrap_or("?"),
            data["api"],
            data["pid"],
            data["connections"],
            data["requests"],
            data["url"].as_str().unwrap_or("")
        );
    } else {
        println!("agent-context stopped")
    }
    if data["upgrade_available"] == true {
        println!("A newer CLI is installed. Use agent-context restart to activate it.");
    }
    if let Some(path) = data["root"].as_str() {
        println!("Vault: {path}")
    }
}
