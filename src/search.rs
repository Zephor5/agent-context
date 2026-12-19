//! Search live pages and pending notes. Rank using plain text first, then
//! parse Markdown only for the returned hits, not the whole vault.
use crate::{Vault, reading::Page, vault};
use anyhow::Result;
use rmcp::schemars;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const INDEX: &str = "wiki/index.md";

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub path: String,
    pub layer: &'static str,
    pub title: String,
    pub score: usize,
    pub matched: Vec<String>,
    pub snippet: String,
    pub revision: String,
    pub chars: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matched_sections: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub has_conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_summary: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub normalized: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub compiled: bool,
}

/// Keep all ranked paths, but spend the preview budget on the first three.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, schemars::JsonSchema, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Detail {
    #[default]
    Compact,
    Full,
}

pub fn results_json(hits: &[Hit], detail: Detail) -> serde_json::Result<String> {
    if detail == Detail::Full {
        return serde_json::to_string(hits);
    }
    let mut rows = hits
        .iter()
        .map(serde_json::to_value)
        .collect::<serde_json::Result<Vec<_>>>()?;
    for row in rows.iter_mut().skip(3) {
        if let Some(fields) = row.as_object_mut() {
            fields.retain(|key, value| {
                matches!(
                    key.as_str(),
                    "path"
                        | "matched"
                        | "normalized"
                        | "compiled"
                        | "scope"
                        | "updated"
                        | "conflict_summary"
                        | "has_conflict"
                ) && *value != false
            });
        }
    }
    serde_json::to_string(&rows)
}

// Only fold separators *inside* ASCII identifiers. Do not concatenate
// paragraphs, CJK phrases, or arbitrary words separated by whitespace.
fn separator(bytes: &[u8], i: usize, ch: char) -> bool {
    matches!(ch, '_' | '-' | '.' | '/')
        && i > 0
        && bytes[i - 1].is_ascii_alphanumeric()
        && bytes.get(i + 1).is_some_and(u8::is_ascii_alphanumeric)
}
fn canonical(text: &str, fold: bool) -> String {
    let lower = text.to_lowercase();
    if !fold {
        return lower;
    }
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    for (i, ch) in lower.char_indices() {
        if separator(bytes, i, ch) {
            continue;
        }
        out.push(ch)
    }
    out
}

pub(crate) struct Query {
    terms: Vec<(String, String)>,
    folded: bool,
}
impl Query {
    pub fn new(terms: &[String], folded: bool) -> Self {
        let mut seen = HashSet::new();
        let terms = terms
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .filter_map(|s| {
                let key = canonical(s, folded);
                if folded
                    && (key.len() < 4
                        || !key.bytes().all(|b| b.is_ascii_alphanumeric())
                        || !key.bytes().any(|b| b.is_ascii_alphabetic()))
                {
                    return None;
                }
                seen.insert(key.clone()).then(|| (s.to_string(), key))
            })
            .collect();
        Self { terms, folded }
    }
    pub fn empty(&self) -> bool {
        self.terms.is_empty()
    }
    pub fn coverage(&self, text: &str) -> usize {
        let text = canonical(text, self.folded);
        self.terms.iter().filter(|(_, t)| text.contains(t)).count()
    }
    pub fn first(&self, line: &str) -> Option<usize> {
        let hay = canonical(line, self.folded);
        let pos = self.terms.iter().filter_map(|(_, t)| hay.find(t)).min()?;
        // Translate a normalized byte offset into the original character index.
        let mut n = 0;
        let bytes = line.as_bytes();
        for (k, (i, ch)) in line.char_indices().enumerate() {
            if n >= pos {
                return Some(k);
            }
            if self.folded && separator(bytes, i, ch) {
                continue;
            }
            n += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        }
        Some(0)
    }
}

struct Document {
    path: String,
    title: String,
    text: String,
    compiled: bool,
}

fn ranked<'a>(docs: &'a [Document], q: &Query) -> Vec<(&'a Document, Vec<String>, usize)> {
    let mut found = vec![];
    if q.empty() {
        return found;
    }
    for d in docs {
        let hay = canonical(&d.text, q.folded);
        let head = canonical(&format!("{} {}", d.title, d.path), q.folded);
        let mut score = 0;
        let mut matched = vec![];
        for (original, t) in &q.terms {
            let count = hay.matches(t).count() + if head.contains(t) { 5 } else { 0 };
            if count > 0 {
                matched.push(original.clone());
                score += count;
            }
        }
        if !matched.is_empty() {
            found.push((d, matched, score));
        }
    }
    let explicit = q.terms.iter().any(|(_, k)| {
        matches!(
            k.as_str(),
            "index" | "index.md" | "wiki/index" | "wiki/index.md" | "索引"
        )
    });
    // Preserve the existing order among real articles. An explicit index
    // lookup should still find it, even on a very broad topic.
    let secondary = |d: &Document| {
        if explicit {
            d.path != INDEX
        } else {
            d.path == INDEX
        }
    };
    found.sort_by(|(a, ma, sa), (b, mb, sb)| {
        secondary(a)
            .cmp(&secondary(b))
            .then_with(|| mb.len().cmp(&ma.len()))
            .then_with(|| sb.cmp(sa))
            .then_with(|| a.path.cmp(&b.path))
    });
    found
}

pub fn search(vault: &Vault, terms: &[String], limit: usize) -> Result<Vec<Hit>> {
    search_with_history(vault, terms, limit, false)
}

pub fn search_with_history(
    vault: &Vault,
    terms: &[String],
    limit: usize,
    include_compiled: bool,
) -> Result<Vec<Hit>> {
    let mut query = Query::new(terms, false);
    if query.empty() {
        return Ok(vec![]);
    }
    let compiled = vault.compiled()?;
    let mut paths = vault.wiki_files()?;
    paths.extend(
        vault
            .raw_files()?
            .into_iter()
            .filter(|p| include_compiled || !compiled.contains(p)),
    );
    let mut docs = Vec::with_capacity(paths.len());
    for path in paths {
        let Ok(text) = vault.read(&path) else {
            continue;
        };
        docs.push(Document {
            compiled: compiled.contains(&path),
            title: title_of(&path, &text),
            path,
            text,
        });
    }
    let mut hits = ranked(&docs, &query);
    if hits.iter().all(|(d, _, _)| d.path == INDEX) {
        let fallback = Query::new(terms, true);
        let alternatives = ranked(&docs, &fallback);
        if alternatives.iter().any(|(d, _, _)| d.path != INDEX) {
            hits = alternatives;
            query = fallback;
        }
    }
    Ok(hits
        .into_iter()
        .take(limit.max(1))
        .map(|(d, matched, score)| {
            let page = Page::new(&d.text);
            let sections = page.ranked(&query);
            let conflict_summary = page.conflict_summary();
            Hit {
                path: d.path.clone(),
                layer: if d.path.starts_with("raw/") {
                    "raw"
                } else {
                    "wiki"
                },
                title: d.title.clone(),
                score,
                matched,
                revision: vault::fingerprint(&d.path, d.text.as_bytes()),
                snippet: page.snippet(&query, &d.title),
                updated: page.updated.clone(),
                chars: d.text.chars().count(),
                matched_sections: sections.iter().take(3).map(|h| h.name.clone()).collect(),
                scope: page.scope_summary(),
                has_conflict: conflict_summary.is_some(),
                conflict_summary,
                normalized: query.folded,
                compiled: d.compiled,
            }
        })
        .collect())
}

pub fn title_of(path: &str, text: &str) -> String {
    if let Some(title) = vault::frontmatter(text).and_then(|fm| fm.get("title").cloned()) {
        return vault::scalar(&title);
    }
    vault::body(text)
        .lines()
        .find_map(|s| s.strip_prefix("# ").map(str::to_owned))
        .unwrap_or_else(|| {
            path.rsplit('/')
                .next()
                .unwrap_or(path)
                .trim_end_matches(".md")
                .to_owned()
        })
}
