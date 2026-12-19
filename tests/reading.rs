mod common;
use agent_context::{
    Vault,
    reading::{self, Mode},
    search,
};
use common::{new_vault, write};

fn t(terms: &[&str]) -> Vec<String> {
    terms.iter().map(|s| s.to_string()).collect()
}
fn long_page() -> String {
    format!(
        "---\nupdated: 2026-10-20\ntags: [work]\n---\n# Current\n\nKeep the lead.\n\n## 适用范围\n\n仅限测试。\n\n## 启动\n\nUse the http_listener locally.\n\n### 嵌套\n\nKeep the child [[ref]].\n\n## 其他\n\n{}\n\n## Logging\n\nCheck eventCount here.\n\n## Sources\n\n- [[raw/source-id]]\n",
        "无关说明。".repeat(930)
    )
}
fn auto(v: &Vault, terms: &[&str]) -> String {
    reading::read(v, "wiki/service.md", None, None, &t(terms), None).unwrap()
}
#[test]
fn index_and_evidence_do_not_crowd_out_articles() {
    let (_tmp, v) = new_vault("ranking");
    write(
        &v,
        "wiki/index.md",
        "# 索引\n\nservice alpha beta alpha alpha parallel\n",
    );
    write(
        &v,
        "wiki/service.md",
        "# service\n\n## 证据\n\n这里同时包含 alpha 和 beta。\n\n## Sources\n\n- [[raw/alpha-beta]]",
    );
    let hits = search::search(&v, &t(&["alpha", "beta", "parallel"]), 2).unwrap();
    assert_eq!(hits[0].path, "wiki/service.md");
    assert!(hits[0].snippet.contains("同时包含"));
    assert_eq!(hits[0].matched_sections[0], "证据");
    assert_eq!(hits[1].path, "wiki/index.md");
    assert_eq!(
        search::search(&v, &t(&["索引", "beta"]), 1).unwrap()[0].path,
        "wiki/index.md"
    );
    let by_title = search::search(&v, &t(&["service"]), 1).unwrap();
    assert_eq!(by_title[0].snippet, "这里同时包含 alpha 和 beta。");
}

#[test]
fn normalized_identifiers_and_unicode_excerpt_keep_the_original_spelling() {
    let (_tmp, v) = new_vault("aliases");
    write(
        &v,
        "wiki/demo.md",
        &format!(
            "# 手册\n\n## 配置\n\n{} 配置 MAX_EXECUTION.FEATURES，保留大小写。\n",
            "编译器🙂".repeat(120)
        ),
    );
    let q = t(&["maxExecutionFeatures"]);
    let hits = search::search(&v, &q, 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].normalized);
    assert_eq!(hits[0].matched, q);
    assert!(hits[0].snippet.contains("MAX_EXECUTION.FEATURES"));
    assert!(hits[0].snippet.chars().count() <= 202);
    write(
        &v,
        "wiki/other.md",
        "# Direct\n\nUse maxExecutionFeatures instead.",
    );
    let exact = search::search(&v, &q, 5).unwrap();
    assert_eq!(exact.len(), 1);
    assert!(!exact[0].normalized);
    assert_eq!(exact[0].path, "wiki/other.md");
    assert!(
        search::search(&v, &t(&["---", "____"]), 5)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn auto_preserves_context_and_falls_back_when_evidence_is_not_covered() {
    let (_tmp, v) = new_vault("focus");
    let page = long_page();
    write(&v, "wiki/service.md", &page);
    let focused = auto(&v, &["http_listener", "eventCount"]);
    assert!(focused.chars().count() < 700, "{}", focused.chars().count());
    for expected in [
        "Keep the lead",
        "嵌套",
        "[[ref]]",
        "http_listener",
        "eventCount",
        "仅限测试",
        "2026-10-20",
        "mode=full",
    ] {
        assert!(focused.contains(expected), "{expected} missing: {focused}");
    }
    assert!(!focused.contains("无关说明"));
    assert!(auto(&v, &["httpListener"]).contains("节选"));
    assert_eq!(auto(&v, &["http_listener", "eventCount", "无关说明"]), page);
    assert_eq!(auto(&v, &["source-id"]), page);
    assert_eq!(auto(&v, &["nothing-here"]), page);
    assert_eq!(auto(&v, &[]), page);
    write(&v, "raw/long.md", &page);
    assert_eq!(
        reading::read(
            &v,
            "raw/long.md",
            Some(Mode::Auto),
            None,
            &t(&["http_listener"]),
            None
        )
        .unwrap(),
        page
    );
    let hits = search::search(&v, &t(&["eventCount"]), 4).unwrap();
    let article = hits.iter().find(|h| h.path == "wiki/service.md").unwrap();
    assert_eq!(article.scope.as_deref(), Some("仅限测试。"));
    assert_eq!(article.updated.as_deref(), Some("2026-10-20"));
    assert_eq!(article.chars, page.chars().count());
    let repeated = reading::read(
        &v,
        "wiki/service.md",
        None,
        None,
        &[],
        Some(&article.revision),
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&repeated).unwrap()["unchanged"],
        true
    );
    write(&v, "wiki/service.md", "edited");
    assert_eq!(
        reading::read(
            &v,
            "wiki/service.md",
            None,
            None,
            &[],
            Some(&article.revision)
        )
        .unwrap(),
        "edited"
    );
}

#[test]
fn warnings_are_visible_even_outside_the_requested_section() {
    let (_tmp, v) = new_vault("warnings");
    let page = format!(
        "{}\n\n> [!warning] Conflict\n> 旧需求和当前发布范围冲突。\n",
        long_page()
    );
    write(&v, "wiki/service.md", &page);
    let hits = search::search(&v, &t(&["http_listener"]), 1).unwrap();
    assert!(hits[0].has_conflict);
    assert!(
        hits[0]
            .conflict_summary
            .as_deref()
            .unwrap()
            .contains("发布范围")
    );
    assert_eq!(auto(&v, &["http_listener"]), page);
    for (mode, section) in [(Mode::Outline, None), (Mode::Section, Some("启动"))] {
        let view = reading::read(&v, "wiki/service.md", Some(mode), section, &[], None).unwrap();
        assert!(view.contains("旧需求") && view.contains("仅限测试"));
        assert!(!view.contains("无关说明"));
        assert!(view.contains("### 嵌套"));
        assert_eq!(view.contains("Keep the child"), mode == Mode::Section);
    }
}

#[test]
fn only_real_unique_headings_are_addressable() {
    let (_tmp, v) = new_vault("headings");
    let text = "# 指南\n\n## 运行 `build`\n\nOK\n\n~~~\n## 假标题\n> [!warning] Conflict\n~~~\n\n> ## 引用\n\n## 同名\n\none\n\n## 同名\n\ntwo";
    write(&v, "wiki/demo.md", text);
    let view = |s: &str| reading::read(&v, "wiki/demo.md", None, Some(s), &[], None);
    assert!(view("运行 build").unwrap().contains("OK"));
    for title in ["同名", "假标题", "引用", "unknown", ""] {
        assert!(view(title).is_err())
    }
    assert!(!search::search(&v, &t(&["build"]), 1).unwrap()[0].has_conflict);
    assert!(
        reading::read(
            &v,
            "wiki/../AGENTS.md",
            Some(Mode::Outline),
            None,
            &[],
            None
        )
        .is_err()
    );
    assert!(reading::read(&v, "wiki/demo.md", Some(Mode::Section), None, &[], None).is_err());
}

#[test]
fn archived_sources_are_opt_in_and_pending_raw_is_live() {
    let (_tmp, v) = new_vault("archive");
    let note = v
        .capture(&agent_context::vault::Capture {
            title: "Note".into(),
            conclusion: "detail-4141".into(),
            kind: "decision".into(),
            scope: "release only".into(),
            ..Default::default()
        })
        .unwrap();
    let q = t(&["detail-4141"]);
    let hits = search::search(&v, &q, 5).unwrap();
    assert_eq!(hits[0].scope.as_deref(), Some("release only"));
    assert!(!hits[0].compiled);
    v.pending().unwrap();
    v.commit("compile", true).unwrap();
    assert!(search::search(&v, &q, 5).unwrap().is_empty());
    let sources = search::search_with_history(&v, &q, 5, true).unwrap();
    assert!(sources[0].compiled);
    assert_eq!(sources[0].path, note.path);
}

#[test]
fn windows_front_matter_body_and_citations_keep_line_endings() {
    let (_tmp, v) = new_vault("windows");
    let page = long_page().replace('\n', "\r\n");
    write(&v, "wiki/service.md", &page);
    let hits = search::search(&v, &t(&["eventCount"]), 1).unwrap();
    assert_eq!(hits[0].updated.as_deref(), Some("2026-10-20"));
    let excerpt = auto(&v, &["eventCount"]);
    assert!(excerpt.contains("## Logging\r\n"));
    assert!(excerpt.contains("[[raw/source-id]]"));
    assert!(!excerpt.contains("无关说明"));
    assert_eq!(auto(&v, &[]), page);
}

#[test]
fn conditional_wiki_read_still_validates_the_requested_section() {
    let (_tmp, v) = new_vault("cached-section");
    let path = "wiki/cached.md";
    write(
        &v,
        path,
        "# Cached\n\n## Unique\n\ncontent\n\n## Twice\n\none\n\n## Twice\n\ntwo\n",
    );
    let hits = search::search(&v, &t(&["Cached"]), 1).unwrap();
    let read = |section| reading::read(&v, path, None, Some(section), &[], Some(&hits[0].revision));
    let unchanged: serde_json::Value = serde_json::from_str(&read("Unique").unwrap()).unwrap();
    assert_eq!(unchanged["unchanged"], true);
    for section in ["Missing", "Twice", "  "] {
        let normal = reading::read(&v, path, None, Some(section), &[], None).unwrap_err();
        assert_eq!(read(section).unwrap_err().to_string(), normal.to_string());
    }
}

#[test]
fn alerts_inside_lists_protect_all_views_without_making_nested_headings_selectable() {
    let (_tmp, v) = new_vault("list-alert");
    let page = format!(
        "{}\n- decision A\n\n  > [!warning] Conflict\n  > verify B\n  > ## Nested\n\n- decision C\n",
        long_page()
    );
    let path = "wiki/service.md";
    write(&v, path, &page);
    assert_eq!(auto(&v, &["http_listener"]), page);
    for (mode, title) in [(Mode::Outline, None), (Mode::Section, Some("启动"))] {
        let view = reading::read(&v, path, Some(mode), title, &[], None).unwrap();
        assert!(view.contains("verify B"));
    }
    assert!(reading::read(&v, path, None, Some("Nested"), &[], None).is_err());
}
