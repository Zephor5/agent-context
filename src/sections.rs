//! Shared byte ranges for reading wiki sections and editing board entries.
//! Only real document headings count. Quoted examples, list items and
//! fenced code must never be interpreted as editable boundaries.
use anyhow::{Result, bail, ensure};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use std::ops::Range;

#[derive(Debug)]
pub(crate) struct Heading {
    pub level: u8,
    pub name: String,
    pub start: usize,
    pub body: usize,
    /// End of the direct body (before any child heading).
    pub next: usize,
    /// End of this entire subtree.
    pub end: usize,
}

pub(crate) struct Outline {
    pub headings: Vec<Heading>,
    pub warnings: Vec<Range<usize>>,
}

impl Outline {
    pub fn parse(text: &str) -> Self {
        let mut headings: Vec<Heading> = Vec::new();
        let mut warnings = Vec::new();
        let mut parents: Vec<usize> = Vec::new();
        let mut depth = 0;
        let mut name = None::<String>;
        for (event, range) in Parser::new(text).into_offset_iter() {
            match event {
                Event::Start(tag) => {
                    match tag {
                        Tag::Heading { .. } if depth == 0 => name = Some(String::new()),
                        // Alerts also occur inside list items and quoted blocks. Parser
                        // events distinguish those from literal examples in code fences.
                        Tag::BlockQuote(_) => {
                            let first = text[range.clone()]
                                .trim_start()
                                .trim_start_matches('>')
                                .trim_start();
                            if ["[!warning]", "[!conflict]", "[!caution]"]
                                .iter()
                                .any(|marker| {
                                    first
                                        .get(..marker.len())
                                        .is_some_and(|s| s.eq_ignore_ascii_case(marker))
                                })
                            {
                                warnings.push(range.clone());
                            }
                        }
                        _ => {}
                    }
                    depth += 1;
                }
                Event::End(tag) => {
                    depth -= 1;
                    if depth == 0
                        && let TagEnd::Heading(level) = tag
                        && let Some(title) = name.take()
                    {
                        let level = level as u8;
                        if let Some(h) = headings.last_mut() {
                            h.next = range.start;
                        }
                        while let Some(&i) = parents.last()
                            && headings[i].level >= level
                        {
                            headings[i].end = range.start;
                            parents.pop();
                        }
                        parents.push(headings.len());
                        headings.push(Heading {
                            level,
                            name: title.trim().to_owned(),
                            start: range.start,
                            body: range.end,
                            next: text.len(),
                            end: text.len(),
                        });
                    }
                }
                Event::Text(s) | Event::Code(s) => {
                    if let Some(title) = &mut name {
                        title.push_str(&s)
                    }
                }
                Event::SoftBreak | Event::HardBreak => {
                    if let Some(title) = &mut name {
                        title.push(' ')
                    }
                }
                _ => {}
            }
        }
        Self { headings, warnings }
    }

    pub fn find(&self, section: &str) -> Result<&Heading> {
        let requested = section.trim();
        ensure!(
            !requested.is_empty(),
            "section must be a nonempty Markdown heading"
        );
        let mut matches = self.headings.iter().filter(|h| h.name == requested);
        let Some(hit) = matches.next() else {
            bail!("section {requested:?} not found; check the document headings")
        };
        ensure!(
            matches.next().is_none(),
            "ambiguous section {requested:?}: heading occurs more than once"
        );
        Ok(hit)
    }
}

pub(crate) fn replace_body(text: &str, section: &str, value: &str) -> Result<String> {
    let outline = Outline::parse(text);
    let h = outline.find(section)?;
    let before = &text[..h.body];
    let after = &text[h.next..];
    let nl = if before.ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut result = before.to_owned();
    if !result.ends_with('\n') {
        result.push_str(nl)
    }
    let body = value.trim_matches(['\n', '\r']).trim_end();
    if !body.is_empty() {
        result.push_str(nl);
        result.push_str(body);
        result.push_str(nl);
    }
    if !after.is_empty() {
        result.push_str(nl)
    }
    result.push_str(after);
    // An unclosed fence or a new heading could otherwise swallow other
    // agents' sections, even though their bytes were not replaced.
    let check = Outline::parse(&result);
    let titles = |h: &Heading| (h.level, h.name.clone());
    ensure!(
        outline
            .headings
            .iter()
            .map(titles)
            .eq(check.headings.iter().map(titles)),
        "section replacement would change Markdown heading structure"
    );
    Ok(result)
}
