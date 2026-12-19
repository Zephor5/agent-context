//! Compact, source-preserving views. The no-option wiki_read contract is
//! still the exact original Markdown. A focused view never rewrites a page.
use crate::{
    Vault,
    search::Query,
    sections::{Heading, Outline},
    vault,
};
use anyhow::{Result, ensure};
use rmcp::schemars;
use serde::Deserialize;
use std::cmp::Reverse;

const LONG_PAGE: usize = 4_000;
const SNIPPET: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, schemars::JsonSchema, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Full,
    Outline,
    Section,
    Auto,
}

pub(crate) struct Page<'a> {
    body: &'a str,
    outline: Outline,
    pub updated: Option<String>,
    scope: Option<String>,
}

fn clip(s: &str, pos: usize, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_owned();
    }
    let start = pos.saturating_sub(max / 4).min(count - max);
    let mut fragment = String::new();
    if start > 0 {
        fragment.push('…')
    }
    fragment.extend(s.chars().skip(start).take(max));
    if start + max < count {
        fragment.push('…')
    }
    fragment
}
fn archive(title: &str) -> bool {
    matches!(
        title.to_lowercase().as_str(),
        "sources" | "history" | "来源" | "历史" | "历史记录"
    )
}
fn is_scope(title: &str) -> bool {
    matches!(
        title.to_lowercase().as_str(),
        "scope" | "适用范围" | "适用条件" | "适用边界"
    )
}
impl<'a> Page<'a> {
    pub fn new(text: &'a str) -> Self {
        let body = vault::body(text);
        let outline = Outline::parse(body);
        let fm = vault::frontmatter(text).unwrap_or_default();
        let updated = fm
            .get("updated")
            .or_else(|| fm.get("created"))
            .map(|s| vault::scalar(s));
        let scope = fm
            .get("scope")
            .map(|s| vault::scalar(s))
            .or_else(|| {
                outline
                    .headings
                    .iter()
                    .find(|h| is_scope(&h.name))
                    .map(|h| body[h.body..h.end].trim().to_owned())
            })
            .filter(|s| !s.is_empty() && s != "-");
        Self {
            body,
            outline,
            updated,
            scope,
        }
    }

    pub fn scope_summary(&self) -> Option<String> {
        self.scope.as_deref().map(|s| clip(s, 0, 120))
    }

    pub fn conflict_summary(&self) -> Option<String> {
        let range = self.outline.warnings.first()?;
        let mut lines = self.body[range.clone()]
            .lines()
            .map(|s| s.trim_start_matches([' ', '>']).trim());
        let first = lines.next().unwrap_or("");
        let detail = lines
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Some(clip(
            if detail.is_empty() { first } else { &detail },
            0,
            160,
        ))
    }

    /// Rank direct bodies, so parent and child don't get credit twice.
    pub fn ranked(&self, q: &Query) -> Vec<&Heading> {
        let mut rows = vec![];
        for h in &self.outline.headings {
            let coverage = q.coverage(&self.body[h.start..h.next]);
            if coverage == 0 {
                continue;
            }
            let rank = (
                archive(&h.name),
                Reverse(coverage),
                Reverse(q.coverage(&h.name)),
                h.start,
            );
            rows.push((rank, h))
        }
        rows.sort_by_key(|r| r.0);
        rows.into_iter().map(|(_, h)| h).collect()
    }

    pub fn snippet(&self, q: &Query, title: &str) -> String {
        let mut best = None;
        let mut best_rank = None;
        let mut headings = self.outline.headings.iter().peekable();
        let mut section = None;
        let mut offset = 0;
        for raw in self.body.split_inclusive('\n') {
            let start = offset;
            offset += raw.len();
            while headings.peek().is_some_and(|h| h.start <= start) {
                section = headings.next()
            }
            if section.is_some_and(|h| start < h.body) {
                continue;
            }
            let line = raw.trim();
            if line.is_empty()
                || line == title
                || line.starts_with("~~~")
                || line.starts_with("```")
            {
                continue;
            }
            let coverage = q.coverage(line);
            let heading_score = section.map_or(0, |h| q.coverage(&h.name));
            let context = section.is_some_and(|h| archive(&h.name)) || line.starts_with("- [[raw/");
            let rank = (coverage > 0, !context, coverage, heading_score);
            if best_rank.is_none_or(|prev| rank > prev) {
                best = Some(line);
                best_rank = Some(rank);
            }
        }
        best.map(|line| clip(line, q.first(line).unwrap_or(0), SNIPPET))
            .unwrap_or_default()
    }

    fn prefix(&self, path: &str, revision: &str, label: &str) -> String {
        let mut header = format!("> {label} · {path} · revision {revision}");
        if let Some(stamp) = &self.updated {
            header.push_str(&format!(" · {stamp}"))
        }
        header.push_str("\n\n");
        header
    }
    fn constraints(&self, out: &mut String) {
        if let Some(scope) = &self.scope
            && !out.contains(scope)
        {
            out.push_str("## 适用范围\n\n");
            out.push_str(scope);
            out.push_str("\n\n");
        }
        for range in &self.outline.warnings {
            let warning = self.body[range.clone()].trim();
            if !out.contains(warning) {
                out.push_str(warning);
                out.push_str("\n\n")
            }
        }
    }

    // Include short source lists verbatim. Large lists remain directly
    // addressable through section mode instead of dominating every excerpt.
    fn sources(&self, out: &mut String) {
        for h in self
            .outline
            .headings
            .iter()
            .filter(|h| matches!(h.name.to_lowercase().as_str(), "sources" | "来源"))
        {
            let source = self.body[h.start..h.end].trim();
            if out.contains(source) {
                continue;
            }
            if source.chars().count() <= 350 {
                out.push_str(source);
                out.push('\n');
            } else {
                out.push_str(&format!("> 来源详见章节「{}」。\n", h.name));
            }
        }
    }

    fn outline(&self, path: &str, revision: &str) -> String {
        let mut out = self.prefix(path, revision, "目录");
        self.constraints(&mut out);
        for h in &self.outline.headings {
            out.push_str(&format!("{} {}\n", "#".repeat(h.level as usize), h.name));
        }
        if self.outline.headings.is_empty() {
            out.push_str("（无 Markdown 标题）\n")
        }
        out
    }
    fn section(&self, path: &str, revision: &str, title: &str) -> Result<String> {
        let h = self.outline.find(title)?;
        let mut out = self.prefix(path, revision, "章节");
        out.push_str(&self.body[h.start..h.end]);
        out.push_str("\n\n");
        self.constraints(&mut out);
        self.sources(&mut out);
        Ok(out)
    }

    fn focused(&self, path: &str, text: &str, revision: &str, terms: &[String]) -> Option<String> {
        if self.outline.headings.is_empty() || !self.outline.warnings.is_empty() {
            return None;
        }
        let mut query = Query::new(terms, false);
        if query.coverage(text) == 0 {
            query = Query::new(terms, true);
        }
        let first = self.outline.headings.first()?;
        let lead = if first.level == 1 {
            first.next
        } else {
            first.start
        };
        let mut selected = vec![];
        for h in self.ranked(&query) {
            if h.start < lead || archive(&h.name) {
                continue;
            }
            if selected
                .iter()
                .any(|p: &&Heading| p.start <= h.start && p.end >= h.end)
            {
                continue;
            }
            selected.retain(|p| p.start < h.start || p.end > h.end);
            selected.push(h);
            if selected.len() == 2 {
                break;
            }
        }
        if selected.is_empty() {
            return None;
        }
        selected.sort_by_key(|h| h.start);
        let mut excerpt = self.body[..lead].trim_end().to_owned();
        for h in selected {
            excerpt.push_str("\n\n");
            excerpt.push_str(self.body[h.start..h.end].trim_end());
        }
        excerpt.push_str("\n\n");
        self.constraints(&mut excerpt);
        // A match in a third section, an omitted source or front matter can
        // carry the deciding detail. Fail open to the original in that case.
        if query.coverage(&excerpt) < query.coverage(text) {
            return None;
        }
        let mut out = self.prefix(path, revision, "节选 · 需要完整证据时使用 mode=full");
        out.push_str(&excerpt);
        self.sources(&mut out);
        (out.chars().count() < text.chars().count()).then_some(out)
    }
}

pub fn read(
    vault: &Vault,
    path: &str,
    mode: Option<Mode>,
    section: Option<&str>,
    terms: &[String],
    if_revision: Option<&str>,
) -> Result<String> {
    let path = path.trim();
    let mode = mode.unwrap_or(if section.is_some() {
        Mode::Section
    } else if !terms.is_empty() {
        Mode::Auto
    } else {
        Mode::Full
    });
    ensure!(
        (mode == Mode::Section) == section.is_some(),
        "provide section only for section mode"
    );
    ensure!(
        terms.is_empty() || mode == Mode::Auto,
        "terms require auto mode"
    );
    let text = vault.read(path)?;
    let revision = vault::fingerprint(path, text.as_bytes());
    if if_revision == Some(revision.as_str()) {
        // The revision covers the file, not the existence or uniqueness of a heading.
        if let Some(title) = section {
            Outline::parse(vault::body(&text)).find(title)?;
        }
        return Ok(
            serde_json::json!({"unchanged":true,"path":path,"revision":revision}).to_string(),
        );
    }
    match mode {
        Mode::Full => Ok(text),
        Mode::Outline => Ok(Page::new(&text).outline(path, &revision)),
        Mode::Section => Page::new(&text).section(path, &revision, section.unwrap()),
        Mode::Auto => {
            if path.starts_with("raw/")
                || path == "wiki/index.md"
                || terms.is_empty()
                || text.chars().count() <= LONG_PAGE
            {
                return Ok(text);
            }
            Ok(Page::new(&text)
                .focused(path, &text, &revision, terms)
                .unwrap_or(text))
        }
    }
}
