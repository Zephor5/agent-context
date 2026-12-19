//! Per-user service coordination. The lifetime lock belongs to the listener.
//! A separate short lock serializes startup, upgrades and registry changes.
mod http;
pub mod startup;

use agent_context::Vault;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

pub const API: u32 = 1;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn user_home() -> Result<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let p = PathBuf::from(env::var_os(var).context("missing home directory")?);
    ensure!(p.is_absolute(), "home directory must be absolute");
    Ok(p)
}
/// The rendezvous directory must not depend on a shell or GUI's XDG
/// environment. Only AGENT_CONTEXT_HOME deliberately creates an isolated user.
pub fn identity_dir() -> Result<PathBuf> {
    let dir = match env::var_os("AGENT_CONTEXT_HOME") {
        Some(path) => PathBuf::from(path),
        None => user_home()?.join(".config/agent-context"),
    };
    ensure!(
        dir.is_absolute(),
        "agent-context config directory must be absolute"
    );
    Ok(dir)
}

/// Preserve an existing XDG location without moving credentials or the vault.
/// Read-only commands never create the rendezvous record.
pub fn home() -> Result<PathBuf> {
    let id = identity_dir()?;
    if env::var_os("AGENT_CONTEXT_HOME").is_some() {
        return Ok(id);
    }
    let pointer = id.join("location.json");
    let dir = if pointer.try_exists()? {
        serde_json::from_slice::<PathBuf>(&fs::read(pointer)?)
            .context("invalid service location")?
    } else if id.join("config.json").try_exists()? {
        id
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .map(|p| PathBuf::from(p).join("agent-context"))
            .unwrap_or(id)
    };
    ensure!(
        dir.is_absolute(),
        "agent-context config directory must be absolute"
    );
    Ok(dir)
}

fn pin_home() -> Result<()> {
    if env::var_os("AGENT_CONTEXT_HOME").is_some() {
        return Ok(());
    }
    let id = identity_dir()?;
    let guard = open_lock(&id, "location.lock")?;
    guard.lock()?;
    let path = id.join("location.json");
    if !path.try_exists()? {
        let dir = home()?;
        private_dir(&dir)?;
        atomic(&path, &serde_json::to_vec(&dir.canonicalize()?)?)?;
    }
    Ok(())
}

pub fn private_dir(dir: &Path) -> Result<()> {
    let mut opts = fs::DirBuilder::new();
    opts.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        opts.mode(0o700);
    }
    opts.create(dir)?;
    Ok(())
}

pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("missing parent")?;
    private_dir(dir)?;
    let tmp = dir.join(format!(".write-{:016x}.tmp", fastrand::u64(..)));
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    let write = || -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    };
    let result = write();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.with_context(|| format!("write {}", path.display()))
}

pub fn secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("OS randomness: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Mount {
    pub root: PathBuf,
    pub mcp: String,
    pub web: String,
}
impl Mount {
    fn new(root: PathBuf) -> Result<Self> {
        Ok(Self {
            root,
            mcp: secret()?,
            web: secret()?,
        })
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub api: u32,
    pub port: u16,
    pub runtime: PathBuf,
    pub mounts: Vec<Mount>,
    admin: String,
}
impl Config {
    const MISSING: &'static str = "not configured, run agent-context start --root <vault>";

    pub fn read() -> Result<Option<Self>> {
        let path = home()?.join("config.json");
        let data = match fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            data => data?,
        };
        let cfg: Self =
            serde_json::from_slice(&data).with_context(|| format!("read {}", path.display()))?;
        ensure!(
            cfg.api == API,
            "unsupported shared service API {} (need {API}), upgrade the CLI",
            cfg.api
        );
        ensure!(
            !cfg.mounts.is_empty()
                && cfg.admin.len() == 64
                && cfg
                    .mounts
                    .iter()
                    .all(|m| m.root.is_absolute() && m.web.len() == 64 && m.mcp.len() == 64),
            "invalid service configuration"
        );
        Ok(Some(cfg))
    }
    pub fn require() -> Result<Self> {
        Self::read()?.context(Self::MISSING)
    }
    pub fn save(&self) -> Result<()> {
        atomic(
            &home()?.join("config.json"),
            &serde_json::to_vec_pretty(self)?,
        )
    }
    pub fn default_root(&self) -> &Path {
        &self.mounts[0].root
    }
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    pub fn mount(&self, root: &Path) -> Result<&Mount> {
        self.mounts.iter().find(|m|m.root==root).with_context(||format!("{} is not registered; use start --root <dir> --add-vault to allow an additional vault",root.display()))
    }
}

fn open_lock(dir: &Path, name: &str) -> Result<File> {
    private_dir(dir)?;
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))?)
}

fn lock_file(name: &str) -> Result<File> {
    open_lock(&home()?, name)
}

pub fn maintainer_lock() -> Result<File> {
    let guard = open_lock(&identity_dir()?, "maintainer.lock")?;
    guard
        .try_lock()
        .context("another maintainer is running on this machine")?;
    Ok(guard)
}

/// Taking an exclusive lock pins the XDG location. Skip it for empty
/// cleanup operations. Any existing state is still re-read under the lock.
pub fn has_state(names: &[&str]) -> Result<bool> {
    let dir = home()?;
    for name in names {
        let path = dir.join(name);
        if path.is_symlink() || path.try_exists()? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn exclusive(name: &str) -> Result<File> {
    pin_home()?;
    let f = lock_file(name)?;
    f.lock()?;
    Ok(f)
}

fn busy() -> Result<bool> {
    if !home()?.join("service.lock").try_exists()? {
        return Ok(false);
    }
    match lock_file("service.lock")?.try_lock() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub fn canonical(root: &Path) -> Result<PathBuf> {
    Ok(Vault::open(root)?.root().to_path_buf())
}

pub fn remembered() -> Result<Option<PathBuf>> {
    let file = home()?.join("web.json");
    if !file.try_exists()? {
        return Ok(None);
    }
    let data: Value = serde_json::from_slice(&fs::read(&file)?)?;
    let path = Path::new(data["root"].as_str().context("missing root in web.json")?);
    ensure!(path.is_absolute(), "web.json root must be absolute");
    canonical(path)
        .context("invalid saved web.json root")
        .map(Some)
}

pub fn managed() -> Result<PathBuf> {
    let base = env::var_os("XDG_DATA_HOME")
        .or_else(|| {
            if cfg!(windows) {
                env::var_os("LOCALAPPDATA")
            } else {
                None
            }
        })
        .map(PathBuf::from)
        .unwrap_or(user_home()?.join(".local/share"));
    ensure!(base.is_absolute(), "user data directory must be absolute");
    Ok(base.join("agent-context/vault"))
}

pub fn current_vault() -> Result<Option<PathBuf>> {
    let dir = env::current_dir()?;
    if dir.join("raw").is_dir() && dir.join("wiki").is_dir() {
        return canonical(&dir).map(Some);
    }
    Ok(None)
}

/// A configured primary is authoritative, but never silently attach an
/// agent standing in a different vault. An explicit root resolves ambiguity.
pub fn check_current(cfg: &Config) -> Result<()> {
    if let Some(cwd) = current_vault()? {
        ensure!(
            cfg.default_root() == cwd,
            "current vault {} differs from the configured default {}; select --root explicitly",
            cwd.display(),
            cfg.default_root().display()
        );
    }
    Ok(())
}
pub fn counts(path: &Path) -> Result<Value> {
    let vault = Vault::open(path)?;
    Ok(json!({"root":vault.root(),
        "wiki_pages":vault.wiki_files()?.iter().filter(|p|p.as_str()!="wiki/index.md").count(),
        "raw_records":vault.raw_files()?.len(),
        "board_entries":agent_context::board::Board::new(&vault).list(None)?.len()}))
}

pub fn existing() -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if let Some(cwd) = current_vault()? {
        paths.push(cwd);
    }
    if let Some(p) = remembered()? {
        paths.push(p);
    }
    // Both names appeared in older setup instructions.
    for name in ["agent-context", "my-context"] {
        let plain = user_home()?.join(name);
        if plain.join("raw").is_dir() && plain.join("wiki").is_dir() {
            paths.push(canonical(&plain)?)
        }
    }
    let dest = managed()?;
    if dest.try_exists()? {
        paths.push(canonical(&dest)?)
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

pub fn discover() -> Result<Vec<PathBuf>> {
    let mut found = existing()?;
    crate::migrate::client_roots(&mut found)?;
    found.sort();
    found.dedup();
    Ok(found)
}
fn initial(root: Option<&Path>, init: bool) -> Result<PathBuf> {
    if let Some(p) = root {
        return canonical(p);
    }
    let mut found = discover()?;
    ensure!(
        found.len() <= 1,
        "multiple existing vaults: {found:?}. Select one with --root, no automatic merge"
    );
    if let Some(p) = found.pop() {
        return Ok(p);
    }
    ensure!(init, "no vault found; specify --root or run init <dir>");
    let dest = managed()?;
    let parent = dest.parent().context("missing vault parent")?;
    private_dir(parent)?;
    let staging = parent.join(format!(".init-{:016x}", fastrand::u64(..)));
    fs::create_dir(&staging)?;
    let result = Vault::init(&staging).and_then(|_| {
        ensure!(!dest.try_exists()?, "default vault already exists");
        Ok(fs::rename(&staging, &dest)?)
    });
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    canonical(&dest)
}

// A process must survive removal of the plugin or the original CLI. Never
// overwrite a running image (notably, the loader locks it on Windows).
fn stage() -> Result<PathBuf> {
    let bytes = fs::read(env::current_exe()?)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let base = if env::var_os("AGENT_CONTEXT_HOME").is_some() {
        home()?
    } else {
        managed()?.parent().context("no data directory")?.to_owned()
    };
    let path = base
        .join("runtime")
        .join(format!("{VERSION}-{}", &digest[..16]))
        .join(format!("agent-context{}", env::consts::EXE_SUFFIX));
    if !path.try_exists()? || fs::read(&path)? != bytes {
        atomic(&path, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(path)
}

fn agent(seconds: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(seconds)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn decode(mut response: ureq::http::Response<ureq::Body>) -> Result<Value> {
    let code = response.status();
    let body = response
        .body_mut()
        .with_config()
        .limit(32 * 1024 * 1024)
        .read_to_vec()?;
    ensure!(code.is_success(), "shared service returned {code}");
    if body.is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&body)?)
}

// A port number alone is not an identity. Verify the live lock and the
// per-start nonce from the local state directory before sending credentials.
pub fn probe(cfg: &Config) -> Result<Value> {
    ensure!(busy()?, "service is stopped");
    let stamp: Value = serde_json::from_slice(&fs::read(home()?.join("run.json"))?)?;
    let info = decode(agent(2).get(format!("{}/_health", cfg.url())).call()?)?;
    ensure!(
        info["api"] == API
            && info["instance"].is_string()
            && info["instance"] == stamp["instance"]
            && info["name"] == "agent-context",
        "wrong or incompatible service on port {}",
        cfg.port
    );
    Ok(info)
}

pub fn rpc(cfg: &Config, mount: &Mount, request: &Value) -> Result<Value> {
    decode(
        agent(60)
            .post(format!("{}/mcp", cfg.url()))
            .header("Authorization", format!("Bearer {}", mount.mcp))
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .send(serde_json::to_vec(request)?)?,
    )
}

fn admin(cfg: &Config, path: &str, body: Value) -> Result<Value> {
    probe(cfg)?;
    decode(
        agent(5)
            .post(format!("{}/{path}", cfg.url()))
            .header("Authorization", format!("Bearer {}", cfg.admin))
            .header("Content-Type", "application/json")
            .send(serde_json::to_vec(&body)?)?,
    )
}

/// A CLI launched with piped stdio can itself own inheritable pipe handles.
/// Redirecting the daemon's three standard streams does not prevent Windows
/// passing those extra handles to it. The caller then never receives EOF.
#[cfg(windows)]
fn detach_parent_pipes() -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
    };
    for handle in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        // SAFETY: These are borrowed process handles. Only clear the
        // inheritance bit on pipes, leaving the CLI's own I/O open.
        unsafe {
            if GetFileType(handle) == FILE_TYPE_PIPE
                && SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) == 0
            {
                return Err(io::Error::last_os_error()).context("detach CLI pipe from daemon");
            }
        }
    }
    Ok(())
}

fn launch(cfg: &Config) -> Result<()> {
    if busy()? {
        // A login agent can start independently of the CLI startup lock.
        // Let it finish binding before checking the handshake.
        for _ in 0..30 {
            if !busy()? {
                break;
            }
            if probe(cfg).is_ok() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(50));
        }
        if busy()? {
            probe(cfg)?;
            return Ok(());
        }
    }
    // Resolve a stable absolute CWD for a managed service, independent of
    // the terminal or DSH profile that happened to start it.
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(home()?.join("service.log"))?;
    let mut command = Command::new(&cfg.runtime);
    command
        .arg("daemon")
        .current_dir(home()?)
        .env("AGENT_CONTEXT_HOME", home()?)
        .env_remove("AGENT_CONTEXT_ROOT")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(key);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        detach_parent_pipes()?;
        command.creation_flags(0x08000000 | 0x00000200);
    }
    let mut child = command.spawn().context("start staged service")?;
    for _ in 0..150 {
        if let Some(exit) = child.try_wait()? {
            if busy()? && probe(cfg).is_ok() {
                return Ok(());
            }
            bail!(
                "service exited ({exit}), check port {} and {}",
                cfg.port,
                home()?.join("service.log").display()
            )
        }
        if probe(cfg).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    bail!("service readiness timeout on port {}", cfg.port)
}

pub fn ensure_running(
    root: Option<&Path>,
    port: Option<u16>,
    init: bool,
    add: bool,
) -> Result<(Config, Mount)> {
    let _guard = exclusive("startup.lock")?;
    let before = Config::read()?;
    let mut cfg = match &before {
        Some(c) => c.clone(),
        None => {
            // Check the requested port before creating a managed vault.
            let bind = port.unwrap_or(7420);
            let port = std::net::TcpListener::bind(("127.0.0.1", bind))
                .with_context(|| format!("port {bind} unavailable, select a free port explicitly"))?
                .local_addr()?
                .port();
            let path = initial(root, init)?;
            Config {
                api: API,
                port,
                runtime: stage()?,
                mounts: vec![Mount::new(path)?],
                admin: secret()?,
            }
        }
    };
    ensure!(
        port.is_none_or(|p| p == 0 || p == cfg.port),
        "shared port is {}, requested {:?}. Change it explicitly with restart --port",
        cfg.port,
        port
    );
    let primary =
        canonical(cfg.default_root()).context("configured primary vault is unavailable")?;
    ensure!(
        primary == cfg.default_root(),
        "configured vault target changed"
    );
    let requested = match root {
        Some(p) => canonical(p)?,
        None => {
            check_current(&cfg)?;
            primary
        }
    };
    let mut changed = before.is_none();
    if cfg.mount(&requested).is_err() && add {
        cfg.mounts.push(Mount::new(requested.clone())?);
        changed = true;
    }
    let mount = cfg.mount(&requested)?.clone();
    if !cfg.runtime.is_file() && !busy()? {
        cfg.runtime = stage()?;
        changed = true;
    }
    if changed {
        cfg.save()?
    }
    if let Err(e) = launch(&cfg) {
        if changed {
            if let Some(c) = before {
                c.save()?
            } else if !busy()? {
                fs::remove_file(home()?.join("config.json"))?
            }
        }
        return Err(e);
    }
    // Old DSH plugins consult web.json before falling back to their
    // managed vault. Preserve any deliberate legacy selection.
    let legacy = home()?.join("web.json");
    if before.is_none() && !legacy.try_exists()? {
        atomic(
            &legacy,
            &serde_json::to_vec_pretty(&json!({"root":cfg.default_root()}))?,
        )?;
    }
    Ok((cfg, mount))
}

fn halt(cfg: &Config) -> Result<()> {
    if !busy()? {
        return Ok(());
    }
    admin(cfg, "_stop", Value::Null)?;
    for _ in 0..300 {
        if !busy()? {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50))
    }
    bail!("shutdown still draining requests; no second service was started")
}

pub fn stop() -> Result<()> {
    if !has_state(&["config.json"])? {
        return Ok(());
    }
    let _guard = exclusive("startup.lock")?;
    if let Some(c) = Config::read()? {
        halt(&c)?
    }
    Ok(())
}

pub fn restart(port: Option<u16>, rollback: bool, rotate: bool) -> Result<()> {
    ensure!(has_state(&["config.json"])?, Config::MISSING);
    let _guard = exclusive("startup.lock")?;
    let old = Config::require()?;
    let mut next = old.clone();
    let prior = home()?.join("previous-runtime.json");
    next.runtime = if rollback {
        serde_json::from_slice(&fs::read(&prior).context("no previous runtime")?)?
    } else {
        stage()?
    };
    ensure!(next.runtime.is_file(), "runtime is missing");
    if let Some(p) = port {
        ensure!(p > 0, "choose a stable port for restart");
        if p != old.port {
            std::net::TcpListener::bind(("127.0.0.1", p))
                .with_context(|| format!("port {p} unavailable"))?;
        }
        next.port = p;
    }
    if rotate {
        next.admin = secret()?;
        for m in &mut next.mounts {
            *m = Mount::new(m.root.clone())?
        }
    }
    let was_running = busy()?;
    halt(&old)?;
    if let Err(e) = next.save().and_then(|_| launch(&next)) {
        old.save()?;
        if was_running {
            launch(&old).context("could not restore previous runtime")?
        }
        return Err(e);
    }
    if old.runtime != next.runtime {
        atomic(&prior, &serde_json::to_vec(&old.runtime)?)?;
    }
    Ok(())
}

pub fn version_hints(out: &mut Value, cli: &str) {
    let runtime = out
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let available = runtime
        .as_deref()
        .and_then(|v| semver::Version::parse(v).ok())
        .zip(semver::Version::parse(cli).ok())
        .is_some_and(|(live, local)| local.cmp_precedence(&live).is_gt());
    out["runtime_version"] = json!(runtime);
    out["cli_version"] = json!(cli);
    out["compatible"] = if runtime.is_some() {
        json!(out["api"] == API)
    } else {
        Value::Null
    };
    out["upgrade_available"] = json!(available);
    if available {
        out["next"] = json!("restart_to_activate");
    }
}
pub fn status(credentials: Option<&Mount>) -> Result<Value> {
    let mut data = service_info(credentials)?;
    version_hints(&mut data, VERSION);
    Ok(data)
}
fn service_info(credentials: Option<&Mount>) -> Result<Value> {
    let Some(cfg) = Config::read()? else {
        return Ok(json!({"configured":false,"running":false}));
    };
    let mut out = if busy()? {
        admin(&cfg, "_status", Value::Null)?
    } else {
        json!({"running":false})
    };
    out["configured"] = json!(true);
    out["url"] = json!(cfg.url());
    out["root"] = json!(cfg.default_root());
    out["runtime"] = json!(cfg.runtime);
    out["vaults"] = json!(cfg.mounts.iter().map(|m| &m.root).collect::<Vec<_>>());
    if let Some(m) = credentials {
        out["connection"] = json!(m);
    }
    Ok(out)
}

pub fn daemon() -> Result<()> {
    let lock = lock_file("service.lock")?;
    lock.try_lock().context("shared service already running")?;
    let cfg = Config::require()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(http::run(cfg))
}

pub fn web(root: Option<&Path>, port: Option<u16>, open: bool) -> Result<()> {
    let (cfg, m) = ensure_running(root, port, false, false)?;
    let data = admin(&cfg, "_browser", json!({"root":m.root}))?;
    let ticket = data["ticket"].as_str().context("missing browser ticket")?;
    let url = format!("{}/#ticket={ticket}", cfg.url());
    // The legacy DSH plugin treats web.json as its default vault.
    if m.root == cfg.default_root() {
        atomic(
            &home()?.join("web.json"),
            &serde_json::to_vec_pretty(&json!({"root":m.root}))?,
        )?;
    }
    println!(
        "Agent Context: {url}\nVault: {}\nStop with agent-context stop",
        m.root.display()
    );
    if open && let Err(e) = agent_context::web::browse(&url) {
        eprintln!("Cannot open browser ({e}). Open the printed link manually.");
    }
    Ok(())
}

// Existing stdio clients can be upgraded one by one. Never retry a write
// after an ambiguous transport failure.
pub fn bridge(cfg: &Config, m: &Mount, web: bool) -> Result<()> {
    use std::io::BufRead;
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(req) => req,
            Err(_) if !web => {
                let error = json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}});
                writeln!(stdout, "{error}")?;
                stdout.flush()?;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let result = if web {
            let method = req["method"].as_str().unwrap_or_default();
            let path = req["path"].as_str().unwrap_or_default();
            if !path.starts_with("/api/") {
                json!({"status":400,"body":{"error":"expected Web API path"}})
            } else {
                let url = format!("{}{}", cfg.url(), path);
                let client = agent(60);
                let auth = format!("Bearer {}", m.web);
                let mut res = match method {
                    "GET" => client.get(url).header("Authorization", auth).call()?,
                    "POST" | "PUT" | "DELETE" => {
                        let request = match method {
                            "POST" => client.post(url),
                            "PUT" => client.put(url),
                            _ => client.delete(url).force_send_body(),
                        };
                        request
                            .header("Authorization", auth)
                            .header("x-agent-context", "1")
                            .header("content-type", "application/json")
                            .send(serde_json::to_vec(&req["body"])?)?
                    }
                    _ => bail!("invalid Web API method"),
                };
                let body = res
                    .body_mut()
                    .with_config()
                    .limit(32 * 1024 * 1024)
                    .read_to_vec()?;
                json!({"status":res.status().as_u16(),"body":serde_json::from_slice::<Value>(&body).unwrap_or_else(|_|json!({"error":String::from_utf8_lossy(&body)}))})
            }
        } else {
            // A failed HTTP request is local to this frame. Never replay it:
            // even a lost response can follow a successful write.
            let reply = rpc(cfg, m, &req);
            let Some(id) = req.get("id") else { continue };
            match reply {
                Ok(value) if !value.is_null() => value,
                other => {
                    let message = other
                        .err()
                        .map_or_else(|| "empty MCP response".to_owned(), |err| err.to_string());
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":message}})
                }
            }
        };
        serde_json::to_writer(&mut stdout, &result)?;
        writeln!(stdout)?;
        stdout.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_hints_compare_releases_and_prereleases() {
        for (cli, live, available) in [
            ("0.2.0-rc.10", "0.2.0-rc.2", true),
            ("0.2.0", "0.2.0-rc.2", true),
            ("0.2.0", "0.2.0", false),
            ("0.1.0", "0.2.0", false),
        ] {
            let mut v = json!({"version":live,"api":API});
            version_hints(&mut v, cli);
            assert_eq!(v["upgrade_available"], available);
            assert_eq!(v["runtime_version"], live);
            assert_eq!(v["next"] == "restart_to_activate", available)
        }
    }
}
