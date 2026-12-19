//! End-to-end: drive the real binary over stdio JSON-RPC, and the CLI.

mod common;

use common::{TempDir, git_env};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_agent-context");

fn cli(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(BIN)
        .env("AGENT_CONTEXT_HOME", root.parent().unwrap().join("runtime"))
        .env_remove("AGENT_CONTEXT_MAINTAINER")
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn init_vault(tmp: &TempDir) -> std::path::PathBuf {
    git_env();
    let root = tmp.path().join("vault");
    let st = Command::new(BIN).arg("init").arg(&root).status().unwrap();
    assert!(st.success());
    root
}

struct Mcp {
    child: std::process::Child,
    out: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn start(root: &Path) -> Self {
        let mut child = Command::new(BIN)
            .arg("serve")
            .env("AGENT_CONTEXT_HOME", root.join("empty-service"))
            .env("AGENT_CONTEXT_ROOT", root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut m = Self {
            child,
            out,
            next_id: 1,
        };
        let init = m.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test-client", "version": "0"}
            }),
        );
        assert_eq!(init["result"]["serverInfo"]["name"], "agent-context");
        m.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        m
    }

    fn send(&mut self, msg: Value) {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            assert!(
                self.out.read_line(&mut line).unwrap() > 0,
                "server closed stdout"
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == json!(id) {
                return v;
            }
        }
    }

    /// Returns (is_error, text).
    fn call(&mut self, tool: &str, args: Value) -> (bool, String) {
        let r = self.request("tools/call", json!({"name": tool, "arguments": args}));
        let result = &r["result"];
        assert!(result.is_object(), "protocol error: {r}");
        (
            result["isError"].as_bool().unwrap_or(false),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        )
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_capture_search_read() {
    let tmp = TempDir::new("mcp");
    let root = init_vault(&tmp);
    let mut mcp = Mcp::start(&root);

    let tools = mcp.request("tools/list", json!({}));
    let mut names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "board_delete",
            "board_edit",
            "board_list",
            "board_put",
            "board_read",
            "wiki_capture",
            "wiki_read",
            "wiki_search"
        ]
    );
    let capture_schema = &tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "wiki_capture")
        .unwrap()["inputSchema"];
    assert!(capture_schema["properties"]["type"].is_object());
    assert!(capture_schema["properties"]["ref"].is_object());

    let (err, text) = mcp.call(
        "wiki_capture",
        json!({
            "title": "rmcp 3.5 工具返回 Result<String,String>",
            "conclusion": "Err 分支会变成 isError=true 的结果，而不是协议错误",
            "evidence": "rmcp src/handler/server/tool.rs",
            "scope": "rmcp 3.x",
            "type": "finding",
            "tags": ["rust", "mcp"],
            "ref": "rmcp-3.5.0"
        }),
    );
    assert!(!err, "{text}");
    let captured: Value = serde_json::from_str(&text).unwrap();
    let path = captured["path"].as_str().unwrap().to_string();
    assert!(root.join(&path).is_file());

    let (err, text) = mcp.call("wiki_search", json!({"terms": ["isError", "no-such-term"]}));
    assert!(!err);
    let hits: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(hits[0]["path"], path.as_str());
    assert_eq!(hits[0]["layer"], "raw");
    assert_eq!(hits[0]["matched"], json!(["isError"]));

    let (err, text) = mcp.call("wiki_read", json!({"path": path}));
    assert!(!err);
    assert!(text.contains("ref: \"rmcp-3.5.0\""));

    let (err, text) = mcp.call("wiki_read", json!({"path": "../../etc/passwd"}));
    assert!(err);
    assert!(text.starts_with("error:"));

    let (err, text) = mcp.call(
        "wiki_capture",
        json!({"title": "x", "conclusion": "y", "evidence": "", "scope": "", "type": "gossip"}),
    );
    assert!(err, "invalid type must be a tool error: {text}");
}

#[test]
fn mcp_board_roundtrip() {
    let tmp = TempDir::new("mcp-board");
    let root = init_vault(&tmp);
    let mut mcp = Mcp::start(&root);

    let (err, text) = mcp.call("board_list", json!({}));
    assert!(!err, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!([]));

    let (err, text) = mcp.call(
        "board_put",
        json!({"key": "repo:wiki:handoff", "value": "codex: 黑板实现到一半\n下一步写测试", "expect_version": 0}),
    );
    assert!(!err, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["version"], 1);

    let (err, text) = mcp.call("board_list", json!({"query": "黑板"}));
    assert!(!err);
    let list: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(list[0]["key"], "repo:wiki:handoff");
    assert_eq!(list[0]["summary"], "codex: 黑板实现到一半");

    let (err, text) = mcp.call("board_read", json!({"key": "repo:wiki:handoff"}));
    assert!(!err);
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["version"], 1);

    let (err, text) = mcp.call(
        "board_edit",
        json!({"key": "repo:wiki:handoff", "old_text": "下一步写测试", "new_text": "下一步等 CI", "expect_version": 1}),
    );
    assert!(!err, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["version"], 2);
    let (_, text) = mcp.call("board_read", json!({"key": "repo:wiki:handoff"}));
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["value"],
        "codex: 黑板实现到一半\n下一步等 CI"
    );
    let (err, text) = mcp.call(
        "board_edit",
        json!({"key": "repo:wiki:handoff", "old_text": "下一步写测试", "new_text": "x"}),
    );
    assert!(err && text.contains("not found"), "{text}");

    let (err, text) = mcp.call(
        "board_put",
        json!({"key": "repo:wiki:handoff", "value": "x", "expect_version": 0}),
    );
    assert!(err && text.contains("version conflict"), "{text}");

    let (err, text) = mcp.call("board_put", json!({"key": "../x", "value": "x"}));
    assert!(err, "{text}");

    let (err, _) = mcp.call("board_delete", json!({"key":"repo:wiki:handoff"}));
    assert!(err, "unsafe delete must be rejected");
    let (err, text) = mcp.call(
        "board_delete",
        json!({"key":"repo:wiki:handoff","expect_version":2}),
    );
    assert!(!err);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["deleted"],
        true
    );
}

#[test]
fn cli_board() {
    let tmp = TempDir::new("cli-board");
    let root = init_vault(&tmp);
    let (code, out, _) = cli(&root, &["board", "put", "env:sit", "--value", "sit 挂了"]);
    assert_eq!(code, 0, "{out}");
    let (code, out, _) = cli(&root, &["board", "list", "sit"]);
    assert_eq!(code, 0);
    assert!(out.contains("env:sit") && out.contains("sit 挂了"), "{out}");
    let (code, _, err) = cli(
        &root,
        &[
            "board",
            "put",
            "env:sit",
            "--value",
            "x",
            "--expect-version",
            "0",
        ],
    );
    assert_eq!(code, 2, "{err}");
    let (code, out, err) = cli(
        &root,
        &[
            "board",
            "edit",
            "env:sit",
            "--old",
            "挂了",
            "--new",
            "恢复了",
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("version 2"), "{out}");
    let (_, out, _) = cli(&root, &["board", "read", "env:sit"]);
    assert!(out.contains("sit 恢复了"), "{out}");
    let (code, _, err) = cli(
        &root,
        &["board", "edit", "env:sit", "--old", "挂了", "--new", "x"],
    );
    assert_eq!(code, 2, "{err}");
    assert_ne!(cli(&root, &["board", "delete", "env:sit"]).0, 0);
    let (code, out, _) = cli(
        &root,
        &["board", "delete", "env:sit", "--expect-version", "2"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("deleted"));
    let (_, out, _) = cli(&root, &["board", "list"]);
    assert!(out.contains("board is empty"));
}

#[test]
fn concurrent_mcp_processes_capture_without_loss() {
    let tmp = TempDir::new("mcp-procs");
    let root = init_vault(&tmp);
    let workers: Vec<_> = (0..4)
        .map(|p| {
            let root = root.clone();
            std::thread::spawn(move || {
                let mut mcp = Mcp::start(&root);
                for i in 0..20 {
                    let (err, text) = mcp.call(
                        "wiki_capture",
                        json!({"title": "same", "conclusion": format!("p{p} n{i}"),
                               "evidence": "", "scope": "", "type": "finding"}),
                    );
                    assert!(!err, "{text}");
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
    let v = agent_context::Vault::open(&root).unwrap();
    let raws = v.raw_files().unwrap();
    assert_eq!(raws.len(), 80);
    let mut bodies: Vec<String> = raws
        .iter()
        .map(|r| {
            let t = std::fs::read_to_string(root.join(r)).unwrap();
            t.lines().find(|l| l.starts_with('p')).unwrap().to_string()
        })
        .collect();
    bodies.sort();
    bodies.dedup();
    assert_eq!(bodies.len(), 80, "every capture is intact and distinct");
}

#[test]
fn cli_pending_commit_lint_prompt() {
    let tmp = TempDir::new("cli");
    let root = init_vault(&tmp);

    let (code, out, _) = cli(&root, &["pending"]);
    assert_eq!(code, 0);
    assert!(out.contains("no pending"));

    std::fs::create_dir_all(root.join("raw/2026/09")).unwrap();
    std::fs::write(
        root.join("raw/2026/09/2026-09-29-x-0001.md"),
        "---\nid: 1\ntitle: \"X\"\ncreated: 2026-09-29T00:00:00+08:00\ntype: howto\ntags: []\n---\n\n## Conclusion\n\nx\n",
    )
    .unwrap();
    let (code, out, _) = cli(&root, &["pending", "--json"]);
    assert_eq!(code, 0);
    let recs: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(recs[0]["type"], "howto");

    std::fs::write(root.join("wiki/x.md"), "# X\n").unwrap();
    // x.md is not linked from the index yet → lint fails with exit 1
    let (code, out, _) = cli(&root, &["lint", "--json"]);
    assert_eq!(code, 1);
    let rep: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(rep["orphans"][0], "wiki/x.md");

    std::fs::write(root.join("wiki/index.md"), "# Index\n\n- [[x]]\n").unwrap();
    let (code, out, _) = cli(&root, &["lint"]);
    assert_eq!(code, 0, "{out}");

    let (code, out, _) = cli(
        &root,
        &["commit", "--compile", "-m", "compile: 1 raw", "--json"],
    );
    assert_eq!(code, 0);
    let c: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(c["raw_compiled"], 1);

    let (code, out, _) = cli(&root, &["prompt", "maintainer"]);
    assert_eq!(code, 0);
    assert!(out.contains("agent-context pending --json"));

    // missing root outside a vault is a clear error; inside a vault cwd is used
    let out = Command::new(BIN)
        .arg("lint")
        .env_remove("AGENT_CONTEXT_ROOT")
        .env("AGENT_CONTEXT_HOME", tmp.path().join("empty-service"))
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--root"));
    let out = Command::new(BIN)
        .arg("lint")
        .env_remove("AGENT_CONTEXT_ROOT")
        .env("AGENT_CONTEXT_HOME", tmp.path().join("empty-service"))
        .current_dir(&root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn root_environment_and_explicit_override() {
    let tmp = TempDir::new("root-env");
    let root = init_vault(&tmp);
    let missing = tmp.path().join("missing");
    for mode in ["environment", "explicit"] {
        let mut command = Command::new(BIN);
        command
            .arg("lint")
            .current_dir(tmp.path())
            .env("AGENT_CONTEXT_ROOT", &root);
        if mode == "explicit" {
            command
                .arg("--root")
                .arg(&root)
                .env("AGENT_CONTEXT_ROOT", &missing);
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
fn mcp_conditional_board_and_focused_reads() {
    let tmp = TempDir::new("mcp-views");
    let root = init_vault(&tmp);
    let mut mcp = Mcp::start(&root);
    let call = |m: &mut Mcp, name: &str, args: Value| {
        let (error, text) = m.call(name, args);
        assert!(!error, "{name}: {text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let created = call(
        &mut mcp,
        "board_put",
        json!({"key":"task","value":"in progress\n\n## Next\n\nrun tests\n\n## Owner\n\nuser"}),
    );
    let rev = &created["revision"];
    assert!(rev.is_string());
    let listed = call(&mut mcp, "board_list", json!({"snapshot":true}));
    assert_eq!(listed["entries"][0]["revision"], *rev);
    let unchanged = call(
        &mut mcp,
        "board_list",
        json!({"if_revision":listed["revision"]}),
    );
    assert!(unchanged["unchanged"] == true && unchanged.get("entries").is_none());
    let read = call(
        &mut mcp,
        "board_read",
        json!({"key":"task","if_revision":rev}),
    );
    assert!(read["unchanged"] == true && read.get("value").is_none());
    for (name, args) in [
        ("board_delete", json!({"key":"task"})),
        ("board_put", json!({"key":"task","value":"blind"})),
        (
            "board_edit",
            json!({"key":"task","section":"Next","new_text":"blind"}),
        ),
        (
            "board_edit",
            json!({"key":"task","section":"Next","old_text":"run","new_text":"mixed","expect_revision":rev}),
        ),
    ] {
        assert!(mcp.call(name, args).0, "{name}");
    }
    let updated = call(
        &mut mcp,
        "board_edit",
        json!({"key":"task","section":"Next","new_text":"done","expect_revision":rev}),
    );
    let section = call(
        &mut mcp,
        "board_read",
        json!({"key":"task","section":"Next","if_revision":rev}),
    );
    assert_eq!(section["value"], "done");
    assert!(
        mcp.call("board_delete", json!({"key":"task","expect_revision":rev}))
            .0
    );
    assert_eq!(
        call(
            &mut mcp,
            "board_delete",
            json!({"key":"task","expect_revision":updated["revision"]})
        )["deleted"],
        true
    );

    let page = format!(
        "# Deployment\n\n## Health\n\nProbe localEndpoint.\n\n## Other\n\n{}\n",
        "irrelevant ".repeat(500)
    );
    std::fs::write(root.join("wiki/test.md"), &page).unwrap();
    let hits = call(&mut mcp, "wiki_search", json!({"terms":["local-endpoint"]}));
    assert_eq!(hits[0]["matched_sections"][0], "Health");
    assert_eq!(hits[0]["normalized"], true);
    assert_eq!(
        mcp.call("wiki_read", json!({"path":"wiki/test.md"})).1,
        page
    );
    let outline = mcp.call("wiki_read", json!({"path":"wiki/test.md","mode":"outline"}));
    assert!(!outline.0 && outline.1.contains("## Health") && !outline.1.contains("Probe"));
    let view = mcp.call(
        "wiki_read",
        json!({"path":"wiki/test.md","terms":["local-endpoint"]}),
    );
    assert!(!view.0 && view.1.contains("Probe") && !view.1.contains("irrelevant"));
    assert_eq!(
        call(
            &mut mcp,
            "wiki_read",
            json!({"path":"wiki/test.md","if_revision":hits[0]["revision"]})
        )["unchanged"],
        true
    );
}

#[test]
fn cli_snapshots_sections_and_guarded_deletes() {
    let tmp = TempDir::new("cli-views");
    let root = init_vault(&tmp);
    let run = |args: &[&str]| {
        let (code, out, err) = cli(&root, args);
        assert_eq!(code, 0, "{err}");
        out
    };
    run(&[
        "board",
        "put",
        "task",
        "--value",
        "working\n\n## Next\n\nplan",
    ]);
    let list: Value =
        serde_json::from_str(&run(&["board", "list", "--json", "--snapshot"])).unwrap();
    let rev = list["entries"][0]["revision"].as_str().unwrap();
    assert!(
        run(&[
            "board",
            "list",
            "--if-revision",
            list["revision"].as_str().unwrap()
        ])
        .contains("unchanged")
    );
    run(&[
        "board",
        "edit",
        "task",
        "--section",
        "Next",
        "--new",
        "finish",
        "--expect-revision",
        rev,
    ]);
    let read: Value = serde_json::from_str(&run(&[
        "board",
        "read",
        "task",
        "--json",
        "--section",
        "Next",
    ]))
    .unwrap();
    assert_eq!(read["value"], "finish");
    assert_ne!(
        cli(
            &root,
            &["board", "delete", "task", "--expect-revision", rev]
        )
        .0,
        0
    );
    run(&[
        "board",
        "delete",
        "task",
        "--expect-revision",
        read["revision"].as_str().unwrap(),
    ]);
    std::fs::write(
        root.join("wiki/demo.md"),
        "# CLI\n\n## Usage\n\nsample output\n",
    )
    .unwrap();
    assert!(run(&["wiki", "search", "sample"]).contains("Usage"));
    assert!(run(&["wiki", "read", "wiki/demo.md", "--section", "Usage"]).contains("sample output"));
}

#[test]
fn one_maintainer_per_user_covers_all_vaults_until_cleanup() {
    let tmp = TempDir::new("single-maintainer");
    let root = init_vault(&tmp);
    let other = tmp.path().join("other");
    agent_context::Vault::init(&other).unwrap();
    let write = |name: &str| {
        std::fs::write(root.join(format!("raw/{name}.md")), format!("# {name}")).unwrap()
    };
    write("first");
    let begin = || {
        let (code, body, err) = cli(&root, &["maintainer", "begin", "--json"]);
        assert_eq!(code, 0, "{err}");
        serde_json::from_str::<Value>(&body).unwrap()["owner"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let id = begin();
    let duplicate = cli(&root, &["maintainer", "begin", "--json"]);
    assert_ne!(duplicate.0, 0);
    let failure: Value = serde_json::from_str(&duplicate.1).unwrap();
    assert_eq!(failure["code"], "maintainer_busy");
    assert_eq!(failure["next"], "skip_run");
    assert_ne!(cli(&other, &["maintainer", "begin"]).0, 0);
    assert_ne!(cli(&other, &["pending", "--maintainer", &id]).0, 0);
    assert_ne!(cli(&root, &["pending"]).0, 0);
    let pending = ["pending", "--json", "--maintainer", &id];
    let initial = cli(&root, &pending);
    assert_eq!(initial.0, 0);
    write("late");
    assert_eq!(cli(&root, &pending).1, initial.1);
    let peek = cli(&root, &["pending", "--peek", "--json"]);
    assert_eq!(
        serde_json::from_str::<Value>(&peek.1)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_ne!(cli(&root, &["maintainer", "end", "--maintainer", &id]).0, 0);
    assert_ne!(cli(&root, &["commit", "--compile", "-m", "wrong"]).0, 0);
    let out = cli(
        &root,
        &[
            "commit",
            "--compile",
            "--maintainer",
            &id,
            "-m",
            "compile",
            "--json",
        ],
    );
    assert_eq!(out.0, 0, "{}", out.2);
    assert_eq!(
        serde_json::from_str::<Value>(&out.1).unwrap()["raw_compiled"],
        1
    );
    assert_ne!(cli(&other, &["pending"]).0, 0);
    assert_eq!(cli(&root, &["maintainer", "end", "--maintainer", &id]).0, 0);
    let next = begin();
    assert_ne!(
        cli(&root, &["maintainer", "abort", "--maintainer", &id]).0,
        0
    );
    assert_eq!(cli(&root, &["pending", "--maintainer", &next]).0, 0);
    assert_eq!(
        cli(&root, &["maintainer", "abort", "--maintainer", &next]).0,
        0
    );
    let remaining = agent_context::Vault::open(&root)
        .unwrap()
        .pending_paths()
        .unwrap();
    assert_eq!(remaining, vec!["raw/late.md"]);
}

#[test]
fn legacy_pending_rejects_overlap_and_git_failure_is_retryable() {
    use agent_context::{Vault, git};
    let tmp = TempDir::new("compile-retry");
    let root = init_vault(&tmp);
    let v = Vault::open(&root).unwrap();
    let add = |name: &str| {
        std::fs::write(root.join(format!("raw/{name}.md")), format!("# {name}")).unwrap()
    };
    add("yesterday");
    let pending = cli(&root, &["pending", "--json"]);
    assert_eq!(pending.0, 0);
    add("today");
    assert_ne!(cli(&root, &["pending", "--json"]).0, 0);
    std::fs::write(root.join("wiki/topic.md"), "# topic\n").unwrap();
    let log = std::fs::read(root.join("log.md")).unwrap();
    let index = git::run(&root, &["write-tree"]).unwrap();
    let out = Command::new(BIN)
        .env("AGENT_CONTEXT_HOME", tmp.path().join("runtime"))
        .env_remove("AGENT_CONTEXT_MAINTAINER")
        .env("GIT_AUTHOR_NAME", "")
        .arg("--root")
        .arg(&root)
        .args(["commit", "--compile", "-m", "failed attempt"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(git::run(&root, &["write-tree"]).unwrap(), index);
    assert_eq!(std::fs::read(root.join("log.md")).unwrap(), log);
    assert!(v.compiled().unwrap().is_empty());
    assert_eq!(v.pending_paths().unwrap().len(), 2);
    assert_eq!(v.frozen_batch().unwrap().unwrap().len(), 1);
    let result = cli(
        &root,
        &["commit", "--compile", "-m", "retry once", "--json"],
    );
    assert_eq!(result.0, 0, "{}", result.2);
    assert_eq!(
        serde_json::from_str::<Value>(&result.1).unwrap()["raw_compiled"],
        1
    );
    assert_eq!(v.pending_paths().unwrap(), vec!["raw/today.md"]);
    assert_eq!(
        std::fs::read_to_string(root.join("log.md"))
            .unwrap()
            .matches("retry once")
            .count(),
        1
    );
    assert!(!git::has_staged_changes(&root).unwrap());
    assert!(git::run(&root, &["diff", "--stat"]).unwrap().is_empty());
}

#[test]
fn compact_and_full_search_keep_ranking_and_nested_conflicts() {
    let tmp = TempDir::new("compact-search");
    let root = init_vault(&tmp);
    for i in 0..6 {
        let page = format!(
            "---\nupdated: 2026-12-16\n---\n# Guide {i}\n\n## Service\n\nneedle\n\n## Other\n\n- first item\n\n  > [!warning] Conflict\n  > Verify both decisions\n\n## Scope\n\nlocal only\n"
        );
        std::fs::write(root.join(format!("wiki/{i}.md")), page).unwrap();
    }
    let mut mcp = Mcp::start(&root);
    let compact = mcp.call("wiki_search", json!({"terms":["needle"]})).1;
    let full = mcp
        .call("wiki_search", json!({"terms":["needle"],"detail":"full"}))
        .1;
    let rows = |s: &str| serde_json::from_str::<Vec<Value>>(s).unwrap();
    let a = rows(&compact);
    let b = rows(&full);
    assert_eq!(a.len(), 6);
    assert_eq!(a.len(), b.len());
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        assert_eq!(x["path"], y["path"]);
        assert_eq!(x["has_conflict"], true);
        assert_eq!(x["scope"], "local only");
        assert_eq!(x["updated"], "2026-12-16");
        assert!(
            x["conflict_summary"]
                .as_str()
                .unwrap()
                .contains("Verify both")
        );
        assert_eq!(x.get("snippet").is_some(), i < 3);
        assert!(y.get("snippet").is_some());
    }
    assert_eq!(rows(&cli(&root, &["wiki", "search", "needle"]).1), a);
    assert_eq!(
        rows(&cli(&root, &["wiki", "search", "needle", "--detail", "full"]).1),
        b
    );
}

#[cfg(unix)]
#[test]
fn recover_accepted_commit_without_overwriting_a_later_edit() {
    use agent_context::{Vault, git};
    use std::{fs, os::unix::fs::PermissionsExt};
    let tmp = TempDir::new("compile-recovery");
    let root = init_vault(&tmp);
    let v = Vault::open(&root).unwrap();
    fs::write(root.join("raw/initial.md"), "# first").unwrap();
    let log = fs::read(root.join("log.md")).unwrap();
    let hook = root.join(".git/hooks/post-commit");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    git::run(
        &root,
        &["config", "--local", "core.hooksPath", ".git/hooks"],
    )
    .unwrap();
    fs::write(&hook, "#!/bin/sh\nprintf 'manual edit\\n' > log.md\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(cli(&root, &["pending"]).0, 0);
    let failure = cli(&root, &["commit", "--compile", "-m", "accepted once"]);
    assert_ne!(failure.0, 0);
    assert!(failure.2.contains("log.md changed"), "{}", failure.2);
    let head = git::run(&root, &["rev-parse", "HEAD"]).unwrap();
    assert!(v.compiled().unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(root.join("log.md")).unwrap(),
        "manual edit\n"
    );
    assert_ne!(cli(&root, &["maintainer", "recover"]).0, 0);
    fs::write(root.join("log.md"), log).unwrap();
    let batch = root.join(".agent-context/pending.json");
    let frozen = fs::read(&batch).unwrap();
    fs::write(&batch, "[]").unwrap();
    assert_ne!(cli(&root, &["maintainer", "recover"]).0, 0);
    fs::write(batch, frozen).unwrap();
    let stale_index = root.join(".agent-context/tmp/compile.index");
    fs::write(&stale_index, b"orphaned").unwrap();
    let retry = cli(&root, &["maintainer", "recover"]);
    assert!(!stale_index.exists());
    assert_eq!(retry.0, 0, "{}", retry.2);
    assert_eq!(
        serde_json::from_str::<Value>(&retry.1).unwrap()["recovered"]["raw_compiled"],
        1
    );
    assert_eq!(cli(&root, &["maintainer", "recover"]).0, 0);
    assert_eq!(git::run(&root, &["rev-parse", "HEAD"]).unwrap(), head);
    assert_eq!(
        fs::read_to_string(root.join("log.md"))
            .unwrap()
            .matches("accepted once")
            .count(),
        1
    );
    assert_eq!(v.compiled().unwrap().len(), 1);
    assert!(v.frozen_batch().unwrap().is_none());
    assert!(!git::has_staged_changes(&root).unwrap());
    assert!(git::run(&root, &["diff", "--stat"]).unwrap().is_empty());
}

#[test]
fn nested_directory_does_not_commit_enclosing_repository() {
    use agent_context::{Vault, git};
    let tmp = TempDir::new("no-nested-commit");
    let parent = init_vault(&tmp);
    let dir = parent.join("child");
    for name in ["raw", "wiki"] {
        std::fs::create_dir_all(dir.join(name)).unwrap();
    }
    std::fs::write(dir.join("wiki/child.md"), "# Child").unwrap();
    let head = git::run(&parent, &["rev-parse", "HEAD"]).unwrap();
    let v = Vault::open(&dir).unwrap();
    assert!(v.commit("not the parent", false).is_err());
    assert_eq!(git::run(&parent, &["rev-parse", "HEAD"]).unwrap(), head);
    assert!(!git::has_staged_changes(&parent).unwrap());
}
