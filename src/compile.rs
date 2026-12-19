//! A single frozen batch per vault. Build a commit in an isolated Git
//! index; publish metadata to readers only once Git accepted the commit.
use crate::{
    Vault, git,
    vault::{
        COMPILED_FILE, CommitOutcome, PENDING_FILE, RawRecord, TMP_DIR, fingerprint, one_line,
        random_id,
    },
};
use anyhow::{Context, Result, bail, ensure};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const LOG: &str = "log.md";
const JOURNAL: &str = ".agent-context/tmp/commit.json";

pub(crate) fn check_recovery(v: &Vault) -> Result<()> {
    ensure!(
        !v.root().join(JOURNAL).try_exists()?,
        "unfinished maintainer commit; run agent-context maintainer recover before editing"
    );
    Ok(())
}

fn contents(file: &Path) -> Result<Option<String>> {
    ensure!(!file.is_symlink(), "unexpected symlink: {}", file.display());
    match fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn publish(v: &Vault, path: &Path, bytes: &[u8]) -> Result<()> {
    let temp = v
        .root()
        .join(TMP_DIR)
        .join(format!(".publish-{}.tmp", random_id::<12>()?));
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&temp)?;
    let write = || -> Result<()> {
        f.write_all(bytes)?;
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.is_file()
        {
            f.set_permissions(meta.permissions())?;
        }
        f.sync_all()?;
        drop(f);
        fs::rename(&temp, path)?;
        Ok(())
    };
    let result = write();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

impl Vault {
    pub fn peek(&self) -> Result<Vec<RawRecord>> {
        self.pending_paths()?
            .iter()
            .map(|p| self.raw_record(p))
            .collect()
    }
    pub fn frozen_batch(&self) -> Result<Option<Vec<RawRecord>>> {
        check_recovery(self)?;
        let Some(text) = contents(&self.root().join(PENDING_FILE))? else {
            return Ok(None);
        };
        let paths: Vec<String> = serde_json::from_str(&text)?;
        if paths.is_empty() {
            return Ok(None);
        }
        let mut rows = vec![];
        for path in paths {
            ensure!(path.starts_with("raw/"), "invalid pending path");
            self.resolve(&path)?;
            rows.push(self.raw_record(&path)?);
        }
        Ok(Some(rows))
    }
    /// Repeated acquisition must never replace a list already being processed.
    pub fn pending(&self) -> Result<Vec<RawRecord>> {
        let _guard = git::worktree_lock(self)?;
        check_recovery(self)?;
        let file = self.root().join(PENDING_FILE);
        if let Some(old) = contents(&file)? {
            let paths: Vec<String> = serde_json::from_str(&old)?;
            ensure!(
                paths.is_empty(),
                "another maintainer already owns the pending batch; use pending --peek"
            );
        }
        let rows = self.peek()?;
        if !rows.is_empty() {
            let paths: Vec<_> = rows.iter().map(|r| &r.path).collect();
            publish(self, &file, &serde_json::to_vec_pretty(&paths)?)?;
        }
        Ok(rows)
    }
    pub fn abandon_pending(&self) -> Result<()> {
        let _guard = git::worktree_lock(self)?;
        check_recovery(self)?;
        let file = self.root().join(PENDING_FILE);
        if file.try_exists()? {
            fs::remove_file(file)?;
        }
        Ok(())
    }
    pub fn recover_commit(&self) -> Result<Option<CommitOutcome>> {
        let _guard = git::worktree_lock(self)?;
        Index::new(self).discard()?;
        recover(self)
    }

    pub fn commit(&self, message: &str, compile: bool) -> Result<CommitOutcome> {
        let message = one_line(message);
        ensure!(!message.is_empty(), "commit message must not be empty");
        let _guard = git::worktree_lock(self)?;
        check_recovery(self)?;
        let root = self.root();
        require_repo(root)?;
        let (batch, pending) = if compile {
            let source = contents(&root.join(PENDING_FILE))?
                .context("no pending batch recorded — run agent-context pending first")?;
            let batch: Vec<String> = serde_json::from_str(&source)?;
            let pending: std::collections::BTreeSet<_> =
                self.pending_paths()?.into_iter().collect();
            let mut seen = std::collections::BTreeSet::new();
            for p in &batch {
                ensure!(
                    pending.contains(p) && seen.insert(p),
                    "pending batch changed or duplicate: {p}"
                );
            }
            (batch, Some(fingerprint(PENDING_FILE, source.as_bytes())))
        } else {
            (Vec::new(), None)
        };
        let parent = head(root)?;
        let before = git::run(root, &["write-tree"])?;
        let index = Index::new(self);
        index.discard()?;
        index.git(&["read-tree", &before])?;
        ensure!(
            index
                .git(&["diff", "--cached", "--name-only", "--", "raw"])?
                .is_empty(),
            "raw files already staged; review the Git index before compiling"
        );
        // Start exclusions with a glob. An ignored literal path prefix
        // makes git add fail even when that path is an exclusion.
        index.git(&[
            "add",
            "-A",
            "--",
            ".",
            ":(exclude)raw",
            ":(exclude,glob)[b]oard/**",
            ":(exclude,glob)[.]agent-context/**",
        ])?;
        index.git(&[
            "rm",
            "-r",
            "-q",
            "--cached",
            "--ignore-unmatch",
            "--",
            "board",
            ".agent-context/board.lock",
            ".agent-context/tmp",
            ".agent-context/pending.json",
        ])?;
        if batch.is_empty() && index.git(&["diff", "--cached", "--name-only"])?.is_empty() {
            if compile {
                fs::remove_file(root.join(PENDING_FILE))?
            }
            return Ok(CommitOutcome {
                committed: false,
                commit: None,
                raw_compiled: 0,
            });
        }
        let mut files = vec![];
        if !batch.is_empty() {
            let mut args = vec!["add", "--"];
            args.extend(batch.iter().map(String::as_str));
            index.git(&args)?;
            files.push(index.append(COMPILED_FILE, &format!("{}\n", batch.join("\n")))?);
        }
        let stamp = Local::now().format("%Y-%m-%d %H:%M");
        let suffix = if compile {
            format!(" (raw: {})", batch.len())
        } else {
            String::new()
        };
        files.push(index.append(LOG, &format!("- {stamp} {message}{suffix}\n"))?);
        let tx = Transaction {
            parent,
            before,
            tree: index.git(&["write-tree"])?,
            files,
            pending,
            count: batch.len(),
        };
        publish(self, &root.join(JOURNAL), &serde_json::to_vec(&tx)?)?;
        let mut args = vec!["commit", "--quiet", "-m", &message];
        let trailer;
        if compile {
            trailer = format!("Agent-Context: compile\nAgent-Context-Raw: {}", batch.len());
            args.extend(["-m", &trailer]);
        }
        let committed = index.git(&args);
        if let Some(out) = recover(self)? {
            return Ok(out);
        }
        committed?;
        bail!("Git did not create the expected commit")
    }
}

struct Index<'a> {
    root: &'a Path,
    path: PathBuf,
}
impl<'a> Index<'a> {
    // The worktree lock covers every use of this path. A stable name
    // allows recovery to discard an index left by a terminated process.
    fn new(v: &'a Vault) -> Self {
        Self {
            root: v.root(),
            path: v.root().join(TMP_DIR).join("compile.index"),
        }
    }
    fn discard(&self) -> Result<()> {
        for path in [&self.path, &self.path.with_extension("index.lock")] {
            match fs::remove_file(path) {
                Ok(()) => (),
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
    fn git(&self, args: &[&str]) -> Result<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.root)
            .env("GIT_INDEX_FILE", &self.path)
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }
    fn append(&self, name: &str, line: &str) -> Result<Edit> {
        let original = contents(&self.root.join(name))?;
        let mut text = original.clone().unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n')
        }
        text.push_str(line);
        let mut hash = Command::new("git")
            .arg("-C")
            .arg(self.root)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        hash.stdin.take().unwrap().write_all(text.as_bytes())?;
        let out = hash.wait_with_output()?;
        ensure!(out.status.success(), "could not stage {name}");
        let blob = String::from_utf8(out.stdout)?;
        self.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            blob.trim(),
            name,
        ])?;
        Ok(Edit {
            name: name.to_owned(),
            before: original.map(|s| fingerprint(name, s.as_bytes())),
        })
    }
}
impl Drop for Index<'_> {
    fn drop(&mut self) {
        let _ = self.discard();
    }
}

#[derive(Serialize, Deserialize)]
struct Edit {
    name: String,
    before: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Transaction {
    parent: Option<String>,
    before: String,
    tree: String,
    files: Vec<Edit>,
    pending: Option<String>,
    count: usize,
}

fn require_repo(root: &Path) -> Result<()> {
    // Never let Git walk into a source checkout surrounding a non-Git vault.
    ensure!(
        Path::new(&git::run(root, &["rev-parse", "--show-toplevel"])?).canonicalize()? == root,
        "vault must have its own Git repository"
    );
    Ok(())
}

fn head(root: &Path) -> Result<Option<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()?;
    match out.status.code() {
        Some(0) => Ok(Some(String::from_utf8(out.stdout)?.trim().to_owned())),
        Some(1) => Ok(None),
        _ => bail!("cannot inspect vault HEAD"),
    }
}

/// A crash before git commit needs no rollback. A crash after it replays
/// only the exact, already-committed tree. Never repeat a log append.
fn recover(v: &Vault) -> Result<Option<CommitOutcome>> {
    let root = v.root();
    let journal = root.join(JOURNAL);
    let Some(data) = contents(&journal)? else {
        return Ok(None);
    };
    let tx: Transaction = serde_json::from_str(&data).context("invalid commit journal")?;
    require_repo(root)?;
    let current = head(root)?;
    if current == tx.parent {
        fs::remove_file(journal)?;
        return Ok(None);
    }
    ensure!(
        git::run(root, &["rev-parse", "HEAD^{tree}"])? == tx.tree
            && git::run(root, &["show", "-s", "--format=%P", "HEAD"])?
                == tx.parent.as_deref().unwrap_or_default(),
        "unexpected Git history during recovery; inspect the vault before retrying"
    );
    let index = git::run(root, &["write-tree"])?;
    ensure!(
        index == tx.before || index == tx.tree,
        "Git index changed, refusing to overwrite staged changes"
    );
    let batch = root.join(PENDING_FILE);
    if let Some(expected) = &tx.pending
        && let Some(data) = contents(&batch)?
    {
        ensure!(
            fingerprint(PENDING_FILE, data.as_bytes()) == *expected,
            "pending batch changed during recovery"
        );
    }
    // Check every precondition before exposing any of the changes. The
    // committed blobs are authoritative even after a partially completed replay.
    let mut edits = Vec::new();
    for f in &tx.files {
        ensure!(
            matches!(f.name.as_str(), LOG | COMPILED_FILE),
            "invalid transaction path"
        );
        let file = root.join(&f.name);
        let now = contents(&file)?;
        let blob = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["cat-file", "blob", &format!("{}:{}", tx.tree, f.name)])
            .output()?;
        ensure!(blob.status.success(), "cannot read committed {}", f.name);
        if now.as_deref().map(str::as_bytes) == Some(blob.stdout.as_slice()) {
            continue;
        }
        ensure!(
            now.map(|s| fingerprint(&f.name, s.as_bytes())) == f.before,
            "{} changed during recovery",
            f.name
        );
        edits.push((file, blob.stdout));
    }
    for (file, bytes) in edits {
        publish(v, &file, &bytes)?;
    }
    if index != tx.tree {
        git::run(root, &["read-tree", &tx.tree])?;
    }
    if tx.pending.is_some() && batch.try_exists()? {
        fs::remove_file(batch)?
    }
    fs::remove_file(journal)?;
    Ok(Some(CommitOutcome {
        committed: true,
        commit: Some(git::run(root, &["rev-parse", "--short", "HEAD"])?),
        raw_compiled: tx.count,
    }))
}
