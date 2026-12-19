//! Track the managed MCP node or instruction block independently of the
//! surrounding file. The whole-file fingerprint still detects races between
//! preview and publication and enables byte-exact rollback when possible.
use super::{
    Client, digest,
    setup::{BEGIN, END},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use toml_edit::DocumentMut;

#[derive(Clone, Serialize, Deserialize)]
enum Part {
    Server { codex: bool, name: String },
    Rules,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Managed {
    part: Part,
    hash: String,
}

fn config(text: &str, codex: bool) -> Result<Value> {
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    if codex {
        toml_edit::de::from_str(text).map_err(|_| anyhow::anyhow!("invalid client TOML"))
    } else {
        Ok(serde_json::from_str(text)?)
    }
}

fn block(text: &str) -> Result<Option<std::ops::Range<usize>>> {
    if !text.contains(BEGIN) && !text.contains(END) {
        return Ok(None);
    }
    ensure!(
        text.matches(BEGIN).count() == 1 && text.matches(END).count() == 1,
        "ambiguous rules markers"
    );
    let from = text.find(BEGIN).unwrap();
    let to = text.find(END).unwrap();
    ensure!(from < to, "invalid rule markers");
    Ok(Some(from..to + END.len()))
}

impl Part {
    fn signature(&self, text: &str) -> Result<String> {
        match self {
            Self::Rules => {
                let range = block(text)?.context("managed block removed")?;
                Ok(digest(&text[range]))
            }
            Self::Server { codex, name } => {
                let doc = config(text, *codex)?;
                let node = doc[if *codex { "mcp_servers" } else { "mcpServers" }]
                    .get(name)
                    .context("managed server removed")?;
                Ok(digest(&serde_json::to_string(node)?))
            }
        }
    }
}

impl Managed {
    pub(super) fn new(client: Client, rules: bool, text: &str) -> Result<Self> {
        let part = if rules {
            Part::Rules
        } else {
            let codex = client == Client::Codex;
            let doc = config(text, codex)?;
            let table = &doc[if codex { "mcp_servers" } else { "mcpServers" }];
            let name = if table.get("agent-context").is_some() {
                "agent-context"
            } else {
                "agent-wiki"
            };
            Part::Server {
                codex,
                name: name.into(),
            }
        };
        Ok(Self {
            hash: part.signature(text)?,
            part,
        })
    }

    pub(super) fn matches(&self, text: &str) -> bool {
        self.part.signature(text).is_ok_and(|s| s == self.hash)
    }

    // Both arguments are private file contents. Do not include them in errors.
    pub(super) fn undo(&self, now: &str, before: &str) -> Result<String> {
        ensure!(self.matches(now), "managed configuration changed");
        match &self.part {
            Part::Rules => {
                let range = block(now)?.context("missing rule block")?;
                let old = block(before)?.map(|r| &before[r]).unwrap_or_default();
                let mut text = now.to_owned();
                text.replace_range(range, old);
                Ok(text)
            }
            Part::Server { codex: true, name } => {
                let parse = |text: &str| {
                    text.parse::<DocumentMut>()
                        .map_err(|_| anyhow::anyhow!("invalid Codex TOML"))
                };
                let mut doc = parse(now)?;
                let old = parse(before)?;
                let servers = doc["mcp_servers"]
                    .as_table_like_mut()
                    .context("expected Codex server table")?;
                if let Some(node) = old.get("mcp_servers").and_then(|t| t.get(name)) {
                    servers.insert(name, node.clone());
                } else {
                    servers.remove(name);
                    if servers.is_empty() && old.get("mcp_servers").is_none() {
                        doc.remove("mcp_servers");
                    }
                }
                Ok(doc.to_string())
            }
            Part::Server { codex: false, name } => {
                let mut doc = config(now, false)?;
                let old = config(before, false)?;
                let servers = doc["mcpServers"]
                    .as_object_mut()
                    .context("expected JSON MCP servers object")?;
                if let Some(node) = old["mcpServers"].get(name) {
                    servers.insert(name.clone(), node.clone());
                } else {
                    servers.remove(name);
                    if servers.is_empty() && old.get("mcpServers").is_none() {
                        doc.as_object_mut().unwrap().remove("mcpServers");
                    }
                }
                Ok(serde_json::to_string_pretty(&doc)? + "\n")
            }
        }
    }
}
