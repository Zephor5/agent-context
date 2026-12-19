//! A maintainer spans several independent shell commands. One durable owner
//! per OS user covers the interval between them. A nonblocking OS lock
//! protects transitions, including against a simultaneous scheduled run.
use crate::service;
use agent_context::{
    Vault,
    vault::{CommitOutcome, RawRecord},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
struct Owner {
    id: String,
    root: PathBuf,
    started: String,
    // Legacy pending -> commit --compile runs release at commit.
    implicit: bool,
}

#[derive(clap::Subcommand)]
pub enum Action {
    /// Reserve the machine for one maintenance session
    Begin,
    /// Inspect the current session, including its recovery ID
    Status,
    /// Release after all work including board cleanup is complete
    End,
    /// Discard just the pending selection and release an interrupted session
    Abort,
    /// Finish publishing a commit accepted by Git before an interruption
    Recover,
}

fn path() -> Result<PathBuf> {
    Ok(service::identity_dir()?.join("maintainer.json"))
}
fn owner() -> Result<Option<Owner>> {
    let p = path()?;
    if !p.try_exists()? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&fs::read(p)?)?))
}
fn claim(v: &Vault, implicit: bool) -> Result<Owner> {
    let o = Owner {
        id: service::secret()?[..24].to_owned(),
        root: v.root().into(),
        started: chrono::Local::now().to_rfc3339(),
        implicit,
    };
    service::atomic(&path()?, &serde_json::to_vec(&o)?)?;
    Ok(o)
}
#[derive(Debug)]
struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("maintainer busy")
    }
}

/// A scheduled invocation can distinguish a harmless skip from a failed job.
pub fn error_json(e: &anyhow::Error) -> serde_json::Value {
    let busy = e.is::<Busy>()
        || matches!(
            e.downcast_ref::<fs::TryLockError>(),
            Some(fs::TryLockError::WouldBlock)
        );
    if busy {
        json!({"ok":false,"code":"maintainer_busy","next":"skip_run"})
    } else {
        json!({"ok":false,"code":"maintenance_failed","next":"inspect_maintainer_status"})
    }
}

fn busy(o: &Owner) -> anyhow::Error {
    anyhow::anyhow!(
        "active since {} in {}; check maintainer status before resuming",
        o.started,
        o.root.display()
    )
    .context(Busy)
}
fn checked(v: &Vault, id: Option<&str>, permit_legacy: bool) -> Result<Option<Owner>> {
    let active = owner()?;
    match &active {
        Some(o)
            if o.root != v.root()
                || !(id == Some(o.id.as_str())
                    || (permit_legacy && o.implicit && id.is_none())) =>
        {
            return Err(busy(o));
        }
        None if id.is_some() => bail!("no matching maintainer session"),
        _ => {}
    }
    Ok(active)
}
fn release() -> Result<()> {
    Ok(fs::remove_file(path()?)?)
}

pub fn pending(v: &Vault, id: Option<&str>) -> Result<Vec<RawRecord>> {
    let _guard = service::maintainer_lock()?;
    let active = checked(v, id, false)?;
    if active.is_some()
        && let Some(rows) = v.frozen_batch()?
    {
        return Ok(rows);
    }
    // Record the owner first. A failed selection must not leave a live
    // legacy owner behind, and an empty batch needs no implicit session.
    if active.is_none() {
        claim(v, true)?;
    }
    let rows = v.pending();
    if active.is_none() && !matches!(&rows,Ok(r) if !r.is_empty()) {
        release()?;
    }
    rows
}

pub fn commit(v: &Vault, id: Option<&str>, message: &str, compile: bool) -> Result<CommitOutcome> {
    let _guard = service::maintainer_lock()?;
    let active = checked(v, id, compile)?;
    let outcome = v.commit(message, compile)?;
    if compile && active.is_some_and(|o| o.implicit) {
        release()?
    }
    Ok(outcome)
}

pub fn run(action: Action, root: Option<&Path>, id: Option<&str>) -> Result<()> {
    if matches!(action, Action::Status) {
        println!("{}", json!({"owner":owner()?}));
        return Ok(());
    }
    let _guard = service::maintainer_lock()?;
    let result = match action {
        Action::Begin => {
            if let Some(o) = owner()? {
                return Err(busy(&o));
            }
            let v = crate::open(root)?;
            json!({"owner":claim(&v,false)?})
        }
        Action::Recover => {
            let v = crate::open(root)?;
            let active = checked(&v, id, true)?;
            let done = v.recover_commit()?;
            if done.is_some() && active.is_some_and(|o| o.implicit) {
                release()?
            }
            json!({"recovered":done})
        }
        Action::Abort | Action::End => {
            let active = owner()?.context("no active maintainer")?;
            ensure!(
                id == Some(&active.id),
                "supply --maintainer <id> from the starting session"
            );
            if let Some(root) = root {
                ensure!(
                    root.canonicalize()? == active.root,
                    "different maintainer vault"
                )
            }
            if active.root.try_exists()? {
                let v = Vault::open(&active.root)?;
                if matches!(action, Action::Abort) {
                    v.abandon_pending()?
                } else {
                    ensure!(
                        v.frozen_batch()?.is_none(),
                        "unfinished batch; commit it or explicitly abort"
                    )
                }
            }
            release()?;
            json!({"released":true})
        }
        Action::Status => unreachable!(),
    };
    println!("{result}");
    Ok(())
}
