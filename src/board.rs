//! The blackboard: short-lived working state shared by every agent tool on
//! this machine — cross-tool handoffs, who is using which local resource and
//! why, environment status.
//!
//! Semantics are the opposite of `raw/`: entries are overwritten by key, have
//! no expiry, and are not versioned in git. Keys are free-form; `:` separates
//! segments and maps to directories, so `repo:harness:handoff` is stored as
//! `board/repo/harness/handoff.md` and stays readable in any editor.
//!
//! The board is a note, not a lock: it never decides whether a resource is
//! free. Revisions bind a precondition to the file contents and write ID.
//! Positive numeric versions remain accepted for legacy clients.

use crate::{
    sections::{self, Outline},
    vault::{self, Vault},
};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, FixedOffset, Local, SecondsFormat};
use serde::Serialize;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub const BOARD_DIR: &str = "board";
const LOCK_FILE: &str = ".agent-context/board.lock";
const TMP_DIR: &str = ".agent-context/tmp";
const SUMMARY_CHARS: usize = 120;

/// One line in `board_list`.
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub key: String,
    pub summary: String,
    pub updated_at: String,
    pub version: u64,
    pub revision: String,
}

/// A full entry, as returned by `board_read`.
#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub revision: String,
    pub key: String,
    pub version: u64,
    pub updated_at: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Written {
    pub revision: String,
    pub key: String,
    pub version: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Deleted {
    pub key: String,
    pub deleted: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Expected<'a> {
    pub version: Option<u64>,
    pub revision: Option<&'a str>,
}

impl Expected<'_> {
    fn check(&self, key: &str, current: Option<&Item>, required: bool) -> Result<()> {
        if required && current.is_some() && self.version.is_none() && self.revision.is_none() {
            bail!(
                "version conflict on {key:?}: read the entry first, then supply expect_revision or expect_version"
            );
        }
        if let Some(rev) = self.revision
            && current.is_none_or(|item| item.revision != rev)
        {
            bail!("revision conflict on {key:?}: read the current entry, merge and retry");
        }
        let version = current.map_or(0, |x| x.version);
        if let Some(expected) = self.version
            && (version != expected || (expected == 0 && current.is_some()))
        {
            bail!(
                "version conflict on {key:?}: expected {expected}, current is {version}; read again, merge and retry"
            );
        }
        Ok(())
    }
}

pub enum Edit<'a> {
    Text(&'a str),
    Section(&'a str),
}

#[derive(Serialize)]
pub struct Snapshot {
    pub revision: String,
    pub unchanged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<Entry>>,
}

#[derive(Serialize)]
pub struct View {
    pub key: String,
    pub version: u64,
    pub revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
}

pub struct Board<'a> {
    vault: &'a Vault,
}

impl<'a> Board<'a> {
    pub fn new(vault: &'a Vault) -> Self {
        Self { vault }
    }

    fn dir(&self) -> PathBuf {
        self.vault.root().join(BOARD_DIR)
    }

    /// Entries whose key or value contains every whitespace-separated term of
    /// `query` (case-insensitive), newest first. No query lists everything.
    pub fn list(&self, query: Option<&str>) -> Result<Vec<Entry>> {
        if fs::symlink_metadata(self.dir()).is_ok_and(|m| m.file_type().is_symlink()) {
            bail!("board directory must not be a symlink");
        }
        let terms: Vec<String> = query
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let mut rows: Vec<(Option<DateTime<FixedOffset>>, Entry)> = Vec::new();
        let mut files = Vec::new();
        walk(&self.dir(), &mut files)?;
        for path in files {
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let item = self.parse(&path, &text);
            if !terms.is_empty() {
                let hay = format!("{}\n{}", item.key, item.value).to_lowercase();
                if !terms.iter().all(|t| hay.contains(t.as_str())) {
                    continue;
                }
            }
            let ts = DateTime::parse_from_rfc3339(&item.updated_at).ok();
            rows.push((
                ts,
                Entry {
                    summary: summary(&item.value),
                    version: item.version,
                    revision: item.revision,
                    key: item.key,
                    updated_at: item.updated_at,
                },
            ));
        }
        rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.key.cmp(&b.1.key)));
        Ok(rows.into_iter().map(|(_, e)| e).collect())
    }

    pub fn read(&self, key: &str) -> Result<Item> {
        let key = key.trim();
        let path = self.path_of(key)?;
        match self.load(&path)? {
            Some(item) if item.key == key => Ok(item),
            Some(item) => bail!(
                "no entry {key:?} (the file belongs to {:?}; keys differing only in case share a file on case-insensitive filesystems)",
                item.key
            ),
            None => bail!("no entry {key:?}"),
        }
    }

    /// Hash the entire filtered list, including membership and revisions.
    pub fn snapshot(&self, query: Option<&str>, known: Option<&str>) -> Result<Snapshot> {
        let entries = self.list(query)?;
        let revision =
            vault::fingerprint(query.unwrap_or_default(), &serde_json::to_vec(&entries)?);
        let unchanged = known == Some(revision.as_str());
        Ok(Snapshot {
            revision,
            unchanged,
            entries: (!unchanged).then_some(entries),
        })
    }

    pub fn view(&self, key: &str, section: Option<&str>, known: Option<&str>) -> Result<View> {
        let item = self.read(key)?;
        let unchanged = known == Some(item.revision.as_str());
        let value = if let Some(title) = section {
            let outline = Outline::parse(&item.value);
            let h = outline.find(title)?;
            (!unchanged).then(|| {
                item.value[h.body..h.next]
                    .trim_matches(['\r', '\n'])
                    .trim_end()
                    .to_owned()
            })
        } else {
            (!unchanged).then_some(item.value)
        };
        Ok(View {
            key: item.key,
            version: item.version,
            revision: item.revision,
            updated_at: (!unchanged).then_some(item.updated_at),
            value,
            section: section.map(str::to_owned),
            unchanged,
        })
    }

    pub fn put(&self, key: &str, value: &str, version: Option<u64>) -> Result<Written> {
        self.put_checked(
            key,
            value,
            Expected {
                version,
                revision: None,
            },
        )
    }

    /// Missing preconditions create only. Both preconditions, if passed,
    /// must hold in the same critical section as the atomic replacement.
    pub fn put_checked(&self, key: &str, value: &str, expected: Expected<'_>) -> Result<Written> {
        let key = key.trim();
        let path = self.path_of(key)?;
        let value = clean_value(value)?;
        let _lock = self.lock()?;
        let current = self.current(&path, key)?;
        expected.check(key, current.as_ref(), true)?;
        let version = current.as_ref().map_or(0, |c| c.version);
        self.write_entry(&path, key, value, version)
    }

    pub fn edit(&self, key: &str, old: &str, new: &str, version: Option<u64>) -> Result<Written> {
        self.edit_checked(
            key,
            Edit::Text(old),
            new,
            Expected {
                version,
                revision: None,
            },
        )
    }

    pub fn edit_checked(
        &self,
        key: &str,
        target: Edit<'_>,
        new: &str,
        expected: Expected<'_>,
    ) -> Result<Written> {
        let key = key.trim();
        let path = self.path_of(key)?;
        let _lock = self.lock()?;
        let Some(current) = self.current(&path, key)? else {
            bail!("no entry {key:?}; create it with board_put");
        };
        expected.check(key, Some(&current), matches!(target, Edit::Section(_)))?;
        let edited = match target {
            Edit::Section(title) => sections::replace_body(&current.value, title, new)?,
            // The old text is itself a value precondition: disjoint legacy
            // edits can still commute without a full-entry precondition.
            Edit::Text(old) => {
                if old.is_empty() {
                    bail!("old_text must not be empty")
                }
                match occurrences(&current.value, old) {
                    0 => bail!(
                        "old_text not found in {key:?} (version {}) — board_read it and copy the text exactly, line breaks included",
                        current.version
                    ),
                    1 => current.value.replacen(old, new, 1),
                    _ => bail!(
                        "old_text occurs more than once in {key:?}; include more surrounding text so it matches exactly once"
                    ),
                }
            }
        };
        self.write_entry(&path, key, clean_value(&edited)?, current.version)
    }

    pub fn delete_checked(&self, key: &str, version: Option<u64>) -> Result<Deleted> {
        self.delete_if(
            key,
            Expected {
                version,
                revision: None,
            },
        )
    }

    pub fn delete_if(&self, key: &str, expected: Expected<'_>) -> Result<Deleted> {
        let key = key.trim();
        let path = self.path_of(key)?;
        let _lock = self.lock()?;
        let current = self.load(&path)?.filter(|item| item.key == key);
        expected.check(key, current.as_ref(), true)?;
        if current.is_some() {
            fs::remove_file(&path)?;
            self.prune_empty_dirs(&path);
        }
        Ok(Deleted {
            key: key.to_owned(),
            deleted: current.is_some(),
        })
    }

    // ------------------------------------------------------------ internals

    /// The entry stored at `path`, refusing a file that belongs to a key
    /// differing only in case. Call with the board lock held.
    fn current(&self, path: &Path, key: &str) -> Result<Option<Item>> {
        let current = self.load(path)?;
        if let Some(cur) = &current
            && cur.key != key
        {
            bail!(
                "key {key:?} collides with existing entry {:?} (same file on a case-insensitive filesystem); use that key or a different one",
                cur.key
            );
        }
        Ok(current)
    }

    /// Write `value` as `key` at `version`. Call with the board lock held.
    fn write_entry(&self, path: &Path, key: &str, value: &str, previous: u64) -> Result<Written> {
        let version = previous.checked_add(1).context("board version overflow")?;
        // Version numbers restart at 1 on recreation. Keep a distinct ID
        // even for identical writes in the same second.
        let id = vault::random_id::<16>()?;
        let now = Local::now().to_rfc3339_opts(SecondsFormat::Secs, false);
        let body = format!(
            "---\nkey: {}\nversion: {version}\nupdated_at: {now}\nwrite_id: {id}\n---\n\n{value}\n",
            serde_json::to_string(key).expect("string serialises")
        );
        self.write_atomic(path, &body)?;
        Ok(Written {
            revision: vault::fingerprint(key, body.as_bytes()),
            key: key.to_string(),
            version,
        })
    }

    /// Map a key to its file, rejecting anything that is not a plain
    /// relative name inside `board/`.
    fn path_of(&self, key: &str) -> Result<PathBuf> {
        if key.is_empty() {
            bail!("key must not be empty");
        }
        let mut path = self.dir();
        let segments: Vec<&str> = key.split(':').collect();
        for (i, seg) in segments.iter().enumerate() {
            if seg.is_empty() {
                bail!("key {key:?} has an empty segment (':' separates segments)");
            }
            if seg.starts_with('.') {
                bail!("key segments must not start with '.'");
            }
            if seg
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\'))
            {
                bail!("key must not contain whitespace, '/' or '\\'");
            }
            if i + 1 == segments.len() {
                path.push(format!("{seg}.md"));
            } else {
                path.push(seg);
            }
            // The Web UI is another local writer; do not follow hand-created
            // symlinks out of board/ (also protects MCP/CLI writes).
            if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                bail!("board path must not contain symlinks");
            }
        }
        if fs::symlink_metadata(self.dir()).is_ok_and(|m| m.file_type().is_symlink()) {
            bail!("board directory must not be a symlink");
        }
        Ok(path)
    }

    fn load(&self, path: &Path) -> Result<Option<Item>> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Some(self.parse(path, &text))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            // A directory named like the entry (key `a` next to `a:b`) is not an entry.
            Err(_) if path.is_dir() => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Parse an entry file. Files written by hand without front matter are
    /// still entries: the key comes from the path, version 1, mtime.
    fn parse(&self, path: &Path, text: &str) -> Item {
        let fm = vault::frontmatter(text).unwrap_or_default();
        let key = fm
            .get("key")
            .map(|v| vault::scalar(v))
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| self.key_from_path(path));
        let version = fm
            .get("version")
            .and_then(|v| v.trim().parse().ok())
            .filter(|v| *v > 0)
            .unwrap_or(1);
        let updated_at = fm
            .get("updated_at")
            .map(|v| vault::scalar(v))
            .unwrap_or_else(|| mtime(path));
        let value = if fm.is_empty() {
            text
        } else {
            vault::body(text)
        };
        Item {
            revision: vault::fingerprint(&key, text.as_bytes()),
            key,
            version,
            updated_at,
            value: value.trim_matches('\n').trim_end().to_string(),
        }
    }

    fn key_from_path(&self, path: &Path) -> String {
        let rel = path.strip_prefix(self.dir()).unwrap_or(path);
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        parts.join(":").trim_end_matches(".md").to_string()
    }

    fn lock(&self) -> Result<fs::File> {
        let path = self.vault.root().join(LOCK_FILE);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let f = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;
        f.lock().context("lock the board")?;
        Ok(f)
    }

    fn write_atomic(&self, dest: &Path, body: &str) -> Result<()> {
        let tmp_dir = self.vault.root().join(TMP_DIR);
        fs::create_dir_all(&tmp_dir)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = tmp_dir.join(format!(
            "board-{}-{:016x}.tmp",
            std::process::id(),
            fastrand::u64(..)
        ));
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(body.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, dest).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        Ok(())
    }

    fn prune_empty_dirs(&self, file: &Path) {
        let root = self.dir();
        let mut dir = file.parent();
        while let Some(d) = dir {
            if d == root || !d.starts_with(&root) || fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
    }
}

/// Values are stored without surrounding blank lines or trailing whitespace,
/// and must keep a first line to serve as the summary.
fn clean_value(value: &str) -> Result<&str> {
    let value = value.trim_matches('\n').trim_end();
    if value.trim().is_empty() {
        bail!("value must not be empty; its first line is the entry's summary");
    }
    Ok(value)
}

/// How many times `needle` occurs in `hay`, overlapping matches included,
/// counting no further than 2 (all an edit needs to know).
fn occurrences(hay: &str, needle: &str) -> usize {
    let mut count = 0;
    let mut from = 0;
    while let Some(i) = hay[from..].find(needle) {
        count += 1;
        if count == 2 {
            break;
        }
        let at = from + i;
        from = at + hay[at..].chars().next().map_or(1, char::len_utf8);
    }
    count
}

fn summary(value: &str) -> String {
    let line = value
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut s: String = line.chars().take(SUMMARY_CHARS).collect();
    if line.chars().count() > SUMMARY_CHARS {
        s.push('…');
    }
    s
}

fn mtime(path: &Path) -> String {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| DateTime::<Local>::from(t).to_rfc3339_opts(SecondsFormat::Secs, false))
        .unwrap_or_default()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let ft = entry.file_type()?;
        let path = entry.path();
        if ft.is_dir() {
            walk(&path, out)?;
        } else if ft.is_file() && path.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(path);
        }
    }
    Ok(())
}
