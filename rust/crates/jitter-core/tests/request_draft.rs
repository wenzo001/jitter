//! request_draft 纯逻辑集成测试：模型、cURL 导入/导出、变量展开、预览、旧任务转草稿。
//!
//! 全部用例只做内存计算，不启动任何服务、不发网络请求、不读文件。

use std::collections::HashMap;

use jitter_core::curl_parser::{
    encode_url_for_request, normalize_structured, parse_curl_command, tokenize_curl,
    StructuredRequestInput,
};
use jitter_core::db::TaskRow;
use jitter_core::request_draft::*;
use jitter_core::types::{JsonMap, RedirectMode, RequestOptions, RequestSpec};
use serde_json::{json, Value as Json};

const SAMPLE: &str = r#"curl 'http://127.0.0.1:18081/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87' \
  -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer demo-token' \
  -H 'X-Trace: a:b' \
  -b 'sid=demo; lang=zh' \
  --data-raw '{"userId":42,"profile":{"name":"张三","enabled":true},"ids":[1,2]}'"#;

fn empty_context() -> VariableContext {
    VariableContext::default()
}

fn var(scope: VariableScope, name: &str, value: &str, kind: VariableType) -> VariableEntry {
    VariableEntry {
        scope,
        scope_id: None,
        name: name.to_string(),
        value: value.to_string(),
        r#type: kind,
    }
}

fn global(name: &str, value: &str) -> VariableEntry {
    var(VariableScope::Global, name, value, VariableType::String)
}

fn env_var(name: &str, value: &str) -> VariableEntry {
    var(VariableScope::Environment, name, value, VariableType::String)
}

fn preview_ok(draft: &RequestDraft, context: &VariableContext) -> ResolvedRequest {
    let preview = preview_draft(draft, context);
    assert!(
        preview.ok,
        "preview should be ok, errors: {:#?}",
        preview.errors
    );
    preview.main.expect("main request")
}

fn parse_ok(input: &str) -> RequestDraft {
    let parsed = parse_curl_to_draft(input);
    assert!(
        parsed.errors.is_empty(),
        "parse errors for {input}: {:#?}",
        parsed.errors
    );
    parsed.draft
}

fn header_map(headers: &[HeaderPair]) -> HashMap<String, String> {
    headers
        .iter()
        .map(|pair| (pair.name.clone(), pair.value.clone()))
        .collect()
}

fn header_value<'a>(headers: &'a [HeaderPair], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|pair| pair.name.eq_ignore_ascii_case(name))
        .map(|pair| pair.value.as_str())
}

fn normalize_cookie_for_compare(value: &str) -> String {
    value.replace("; ", ";")
}

/// 用旧解析器做权威对照：合法输入经 draft 预览后的有效配置必须与 `parse_curl_command` 一致。
fn assert_matches_old(input: &str) -> RequestDraft {
    let normalized = normalize_curl_input(input);
    let old = parse_curl_command(&normalized)
        .unwrap_or_else(|error| panic!("old parser rejected {input}: {}", error.0));
    let parsed = parse_curl_to_draft(input);
    assert!(
        parsed.errors.is_empty(),
        "parse errors for {input}: {:#?}",
        parsed.errors
    );
    let preview = preview_draft(&parsed.draft, &empty_context());
    assert!(
        preview.ok,
        "preview errors for {input}: {:#?}",
        preview.errors
    );
    let main = preview.main.expect("main");
    assert_eq!(main.method, old.method, "method mismatch for {input}");
    assert_eq!(
        main.url,
        encode_url_for_request(&old.url),
        "url mismatch for {input}"
    );
    assert_eq!(main.body, old.body, "body mismatch for {input}");

    let mut old_headers: HashMap<String, String> = old
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), value.as_str().unwrap_or("").to_string()))
        .collect();
    let mut new_headers = header_map(&main.headers);
    if let Some(value) = old_headers.get_mut("Cookie") {
        *value = normalize_cookie_for_compare(value);
    }
    if let Some(value) = new_headers.get_mut("Cookie") {
        *value = normalize_cookie_for_compare(value);
    }
    assert_eq!(new_headers, old_headers, "headers mismatch for {input}");

    let old_options = old.options.unwrap_or_default();
    assert_eq!(main.options.insecure, old_options.insecure, "insecure {input}");
    assert_eq!(main.options.redirect, old_options.redirect, "redirect {input}");
    assert_eq!(main.options.timeout_ms, old_options.timeout_ms, "timeout {input}");
    assert_eq!(main.options.proxy, old_options.proxy, "proxy {input}");
    assert_eq!(
        main.options.proxy_authorization, old_options.proxy_authorization,
        "proxy auth {input}"
    );
    parsed.draft
}

fn semantic_compare(original: &ResolvedRequest, reimported: &ResolvedRequest, label: &str) {
    assert_eq!(original.method, reimported.method, "method after {label}");
    assert_eq!(original.url, reimported.url, "url after {label}");
    assert_eq!(original.body, reimported.body, "body after {label}");
    assert_eq!(original.options, reimported.options, "options after {label}");
    assert_eq!(
        header_map(&original.headers),
        header_map(&reimported.headers),
        "headers after {label}"
    );
    assert_eq!(
        original.headers.len(),
        reimported.headers.len(),
        "header count after {label}"
    );
}

fn reimport_actual(main: &ResolvedRequest) -> PreviewResponse {
    let parsed = parse_curl_to_draft(&main.actual_curl);
    assert!(
        parsed.errors.is_empty(),
        "actualCurl re-import errors: {:#?}\ncurl: {}",
        parsed.errors,
        main.actual_curl
    );
    let preview = preview_draft(&parsed.draft, &empty_context());
    assert!(
        preview.ok,
        "actualCurl re-import preview errors: {:#?}\ncurl: {}",
        preview.errors,
        main.actual_curl
    );
    preview
}

// ---------------------------------------------------------------------------
// 1. 第 2 节样本
// ---------------------------------------------------------------------------

#[test]
fn sample_curl_parses_all_parts_and_matches_old_parser() {
    let parsed = parse_curl_to_draft(SAMPLE);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert!(parsed.warnings.is_empty(), "{:#?}", parsed.warnings);
    let draft = &parsed.draft;
    assert_eq!(draft.schema_version, 1);
    assert_eq!(draft.http.source, DraftSource::Curl);
    assert_eq!(draft.http.raw_curl.as_deref(), Some(SAMPLE));
    assert_eq!(draft.http.method, "POST");
    assert_eq!(draft.http.url, "http://127.0.0.1:18081/users/42");
    assert_eq!(draft.http.query.len(), 4);
    assert_eq!(draft.http.query[0].name, "tag");
    assert_eq!(draft.http.query[0].value, "a");
    assert_eq!(draft.http.query[1].name, "tag");
    assert_eq!(draft.http.query[1].value, "b");
    assert_eq!(draft.http.query[2].name, "empty");
    assert_eq!(draft.http.query[2].value, "");
    assert_eq!(draft.http.query[2].has_equals, Some(true));
    assert_eq!(draft.http.query[3].name, "q");
    assert_eq!(draft.http.query[3].value, "中文");
    assert_eq!(
        draft.http.query[3].raw.as_deref(),
        Some("q=%E4%B8%AD%E6%96%87")
    );
    // 两条独立的 tag 必须保留，不能合并
    assert_ne!(draft.http.query[0].id, draft.http.query[1].id);

    let names: Vec<&str> = draft.http.headers.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, vec!["Content-Type", "Authorization", "X-Trace"]);
    assert_eq!(draft.http.headers[0].value, "application/json");
    assert_eq!(draft.http.headers[1].value, "Bearer demo-token");
    assert_eq!(draft.http.headers[2].value, "a:b");
    assert_eq!(draft.http.headers[2].raw.as_deref(), Some("X-Trace: a:b"));

    let cookies: Vec<(&str, &str)> = draft
        .http
        .cookies
        .iter()
        .map(|row| (row.name.as_str(), row.value.as_str()))
        .collect();
    assert_eq!(cookies, vec![("sid", "demo"), ("lang", "zh")]);
    assert_eq!(draft.http.auth.kind, AuthKind::None);

    assert_eq!(draft.http.body.kind, BodyKind::Json);
    let body: Json = serde_json::from_str(&draft.http.body.text).expect("JSON body");
    assert_eq!(body["userId"], json!(42));
    assert_eq!(body["profile"]["name"], json!("张三"));
    assert_eq!(body["profile"]["enabled"], json!(true));
    assert_eq!(body["ids"], json!([1, 2]));

    // params 分类：映射的参数为 applied
    let flags: Vec<&str> = parsed.params.iter().map(|p| p.flag.as_str()).collect();
    assert!(flags.contains(&"URL"));
    assert!(flags.contains(&"-H"));
    assert!(flags.contains(&"-b"));
    assert!(flags.contains(&"--data-raw"));
    assert!(parsed
        .params
        .iter()
        .all(|p| p.kind == CurlParamKind::Applied));

    // 与旧解析器对照
    assert_matches_old(SAMPLE);

    let preview = preview_draft(draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(main.method, "POST");
    assert_eq!(
        main.url,
        "http://127.0.0.1:18081/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87"
    );
    let headers = header_map(&main.headers);
    assert_eq!(headers.get("Content-Type").map(String::as_str), Some("application/json"));
    assert_eq!(headers.get("Authorization").map(String::as_str), Some("Bearer demo-token"));
    assert_eq!(headers.get("X-Trace").map(String::as_str), Some("a:b"));
    assert_eq!(headers.get("Cookie").map(String::as_str), Some("sid=demo; lang=zh"));
    assert!(!headers.contains_key("Accept"), "旧 --data-raw 规则不补 Accept");
    assert_eq!(main.body.as_deref(), Some(draft.http.body.text.as_str()));
    assert_eq!(main.options.insecure, None);
    assert_eq!(main.options.redirect, None);
    assert_eq!(main.options.timeout_ms, None);
    assert_eq!(main.options.proxy, None);
    assert_eq!(main.options.proxy_authorization, None);
    assert!(main.actual_curl.contains("Bearer demo-token"));
    assert!(main.template_curl.contains("Content-Type: application/json"));
    // 原始 cURL 永不因导出改变
    assert_eq!(draft.http.raw_curl.as_deref(), Some(SAMPLE));
    assert_eq!(
        template_curl_of_http(&draft.http),
        main.template_curl,
        "public template helper == preview.templateCurl"
    );
}

#[test]
fn sample_disable_second_tag_removes_it_and_reenable_restores_order() {
    let draft = parse_ok(SAMPLE);
    let mut edited = draft.clone();
    edited.http.query[1].enabled = false;
    let main = preview_ok(&edited, &empty_context());
    assert_eq!(
        main.url,
        "http://127.0.0.1:18081/users/42?tag=a&empty=&q=%E4%B8%AD%E6%96%87"
    );
    assert!(!main.template_curl.contains("tag=b"));
    assert!(!main.actual_curl.contains("tag=b"));

    // 重新启用后顺序恢复（两条 tag 仍是原来两条）
    edited.http.query[1].enabled = true;
    let restored = preview_ok(&edited, &empty_context());
    assert_eq!(
        restored.url,
        "http://127.0.0.1:18081/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87"
    );
}

#[test]
fn sample_edit_nested_json_keeps_types() {
    let mut draft = parse_ok(SAMPLE);
    let mut body: Json = serde_json::from_str(&draft.http.body.text).expect("json");
    body["profile"]["name"] = json!("李四");
    draft.http.body.text = serde_json::to_string(&body).expect("serialize");
    let main = preview_ok(&draft, &empty_context());
    let sent: Json = serde_json::from_str(main.body.as_deref().expect("body")).expect("sent json");
    assert_eq!(sent["profile"]["name"], json!("李四"));
    assert_eq!(sent["userId"], json!(42));
    assert_eq!(sent["profile"]["enabled"], json!(true));
    assert_eq!(sent["ids"], json!([1, 2]));
}

// ---------------------------------------------------------------------------
// 2. 重复/空/无等号/+ 与 %2B/中文/同名头/空头/Cookie 多项/冒号值
// ---------------------------------------------------------------------------

#[test]
fn duplicates_empty_plus_percent_chinese_and_headers_are_preserved() {
    let input = r#"curl 'http://127.0.0.1:18081/t?tag=a&tag=b&empty=&flag&plus=a+b&pct=%2B&cn=%E4%B8%AD%E6%96%87&eq=a=b' -H 'X-Dup: 1' -H 'X-Dup: 2' -H 'X-Empty;' -H 'X-Trace: a:b:c' -b 'a=1; flag2' -d 'x=1&y=a+b'"#;
    let draft = assert_matches_old(input);
    let query: Vec<(&str, &str, Option<bool>)> = draft
        .http
        .query
        .iter()
        .map(|row| (row.name.as_str(), row.value.as_str(), row.has_equals))
        .collect();
    assert_eq!(
        query,
        vec![
            ("tag", "a", Some(true)),
            ("tag", "b", Some(true)),
            ("empty", "", Some(true)),
            ("flag", "", Some(false)),
            ("plus", "a b", Some(true)),
            ("pct", "+", Some(true)),
            ("cn", "中文", Some(true)),
            ("eq", "a=b", Some(true)),
        ]
    );
    assert_eq!(draft.http.query[3].raw.as_deref(), Some("flag"));
    assert_eq!(draft.http.query[4].raw.as_deref(), Some("plus=a+b"));
    assert_eq!(draft.http.query[5].raw.as_deref(), Some("pct=%2B"));
    assert_eq!(
        draft.http.query[7].name, "eq",
        "值里的等号只按第一个等号切分"
    );

    // 未改字段没有二次编码；+ 与 %2B 保持原样
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(
        main.url,
        "http://127.0.0.1:18081/t?tag=a&tag=b&empty=&flag&plus=a+b&pct=%2B&cn=%E4%B8%AD%E6%96%87&eq=a=b"
    );

    // 同名普通 Header 按旧规则以「, 」合并；单值头以后者为准（此处没有）；空值头保留
    let headers = header_map(&main.headers);
    assert_eq!(headers.get("X-Dup").map(String::as_str), Some("1, 2"));
    assert_eq!(headers.get("X-Empty").map(String::as_str), Some(""));
    assert_eq!(headers.get("X-Trace").map(String::as_str), Some("a:b:c"));
    // Cookie 行（含无等号项）合并
    assert_eq!(headers.get("Cookie").map(String::as_str), Some("a=1; flag2"));
    // 正文保持 raw，不重新编码
    assert_eq!(main.body.as_deref(), Some("x=1&y=a+b"));
    assert_eq!(headers.get("Content-Type").map(String::as_str), Some("application/x-www-form-urlencoded"));

    // 冲突与来源在 headerPlan 中可见
    let dup_plan: Vec<&HeaderPlanRow> = main
        .header_plan
        .iter()
        .filter(|row| row.name == "X-Dup")
        .collect();
    assert_eq!(dup_plan.len(), 2);
    assert!(dup_plan.iter().any(|row| row.action == HeaderAction::Merged));
    assert!(dup_plan
        .iter()
        .all(|row| row.reason.contains("合并") || row.reason.contains("最终值")));
    // 隐式 Content-Type 以 implicit 标明
    let ct_plan = main
        .header_plan
        .iter()
        .find(|row| row.action == HeaderAction::Implicit && row.name == "Content-Type")
        .expect("implicit content-type plan");
    assert!(ct_plan.row_id.is_none());
}

#[test]
fn edited_query_rows_are_encoded_once_and_raw_is_ignored_when_stale() {
    let input = r#"curl 'http://127.0.0.1:18081/t?tag=a&plus=a+b&pct=%2B&cn=%E4%B8%AD%E6%96%87'"#;
    let mut draft = parse_ok(input);
    // 仅改 value；即使 raw 未清空（陈旧），也必须按新字段编码一次
    draft.http.query[0].value = "x y&z=1".to_string();
    draft.http.query[1].value = "a b".to_string();
    draft.http.query[1].raw = None;
    draft.http.query[2].value = "+".to_string();
    draft.http.query[2].raw = None;
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(
        main.url,
        "http://127.0.0.1:18081/t?tag=x%20y%26z%3D1&plus=a%20b&pct=%2B&cn=%E4%B8%AD%E6%96%87"
    );
}

#[test]
fn same_name_single_value_headers_are_overridden_and_empty_header_idiom_kept() {
    let input = r#"curl 'http://127.0.0.1:18081/t' -H 'Content-Type: text/plain' -H 'X-A: 1' -H 'Content-Type: application/json' -H 'X-A: 2' -H 'X-Empty;'"#;
    let draft = assert_matches_old(input);
    let main = preview_ok(&draft, &empty_context());
    let headers = header_map(&main.headers);
    assert_eq!(headers.get("Content-Type").map(String::as_str), Some("application/json"));
    // X-A 不是旧规则里的单值头：同名普通 Header 以「, 」合并
    assert_eq!(headers.get("X-A").map(String::as_str), Some("1, 2"));
    assert_eq!(headers.get("X-Empty").map(String::as_str), Some(""));
    // 单值头在首次出现的位置被覆盖（旧 HeaderMap::add 行为）
    let names: Vec<&str> = main.headers.iter().map(|pair| pair.name.as_str()).collect();
    assert_eq!(names, vec!["Content-Type", "X-A", "X-Empty"]);
    // 被覆盖的行在 plan 中标为 overridden，并带 rowId
    let overridden: Vec<&HeaderPlanRow> = main
        .header_plan
        .iter()
        .filter(|row| row.action == HeaderAction::Overridden)
        .collect();
    assert_eq!(overridden.len(), 1);
    assert!(overridden.iter().all(|row| row.row_id.is_some()));
    assert!(overridden.iter().any(|row| row.name == "Content-Type"));
    // X-A 的重复行在 plan 中标为 merged
    let merged: Vec<&HeaderPlanRow> = main
        .header_plan
        .iter()
        .filter(|row| row.action == HeaderAction::Merged && row.name == "X-A")
        .collect();
    assert_eq!(merged.len(), 2);
    // 空值头 `Name;` 惯用法原样保留到模板
    assert!(main.template_curl.contains("-H 'X-Empty;'"));
}

#[test]
fn empty_existing_header_then_duplicate_replaces_without_separator() {
    let input = r#"curl 'http://127.0.0.1:18081/t' -H 'X-A;' -H 'X-A: z'"#;
    assert_matches_old(input);
    let draft = parse_ok(input);
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(header_value(&main.headers, "X-A"), Some("z"));
}

// ---------------------------------------------------------------------------
// 3. Cookie 与显式 Cookie 头合并
// ---------------------------------------------------------------------------

#[test]
fn cookies_merge_with_explicit_cookie_header_in_old_order() {
    let input = r#"curl 'http://127.0.0.1:18081/t' -H 'Cookie: a=1; b=2' -b 'c=3; d=4' -b 'e=5'"#;
    let draft = assert_matches_old(input);
    assert_eq!(draft.http.cookies.len(), 3);
    assert_eq!(draft.http.headers.len(), 1);
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(
        header_value(&main.headers, "Cookie"),
        Some("a=1; b=2; c=3; d=4; e=5")
    );
    // 显式 Cookie 头与 Cookie 行都在 plan 中
    assert!(main
        .header_plan
        .iter()
        .any(|row| row.name == "Cookie" && row.action == HeaderAction::Merged && row.row_id.is_some()));

    // 禁用其中一项 Cookie：只影响该项，顺序保持
    let mut edited = draft.clone();
    edited.http.cookies[1].enabled = false;
    let main = preview_ok(&edited, &empty_context());
    assert_eq!(header_value(&main.headers, "Cookie"), Some("a=1; b=2; c=3; e=5"));
    let disabled_plan = main
        .header_plan
        .iter()
        .find(|row| row.row_id.as_deref() == Some(edited.http.cookies[1].id.as_str()))
        .expect("disabled cookie plan");
    assert_eq!(disabled_plan.action, HeaderAction::Ignored);
}

#[test]
fn cookie_equals_inside_value_and_no_equals_entries() {
    let input = r#"curl 'http://127.0.0.1:18081/t' -b 'token=a=b=c; rawflag'"#;
    let draft = assert_matches_old(input);
    let cookies: Vec<(&str, &str, Option<bool>)> = draft
        .http
        .cookies
        .iter()
        .map(|row| (row.name.as_str(), row.value.as_str(), row.has_equals))
        .collect();
    assert_eq!(cookies, vec![("token", "a=b=c", Some(true)), ("rawflag", "", Some(false))]);
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(header_value(&main.headers, "Cookie"), Some("token=a=b=c; rawflag"));
}

#[test]
fn cookie_values_with_variables_are_encoded_once() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/t".to_string();
    draft.http.cookies.push(KeyValueRow::new("c1", "sid", "{{sid}}"));
    draft.http.cookies.push(KeyValueRow::new("c2", "plain", "a b"));
    let context = VariableContext::current(vec![global("sid", "a b;c=d")], vec![], None, None);
    let main = preview_ok(&draft, &context);
    assert_eq!(
        header_value(&main.headers, "Cookie"),
        Some("sid=a%20b%3Bc%3Dd; plain=a%20b")
    );
}

// ---------------------------------------------------------------------------
// 4. 认证：Basic/Bearer、显式 Authorization 优先级、自定义头
// ---------------------------------------------------------------------------

#[test]
fn basic_and_bearer_flags_map_to_auth_and_match_old_parser() {
    let basic = r#"curl 'http://127.0.0.1:18081/t' -u 'alice:s3cret'"#;
    let draft = assert_matches_old(basic);
    assert_eq!(draft.http.auth.kind, AuthKind::Basic);
    assert_eq!(draft.http.auth.username, "alice");
    assert_eq!(draft.http.auth.password, "s3cret");
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(header_value(&main.headers, "Authorization"), Some("Basic YWxpY2U6czNjcmV0"));
    assert!(main
        .header_plan
        .iter()
        .any(|row| row.name == "Authorization" && row.action == HeaderAction::Implicit));
    assert!(main.template_curl.contains("-u 'alice:s3cret'"));

    let bearer = r#"curl 'http://127.0.0.1:18081/t' --oauth2-bearer 'tok-123'"#;
    let draft = assert_matches_old(bearer);
    assert_eq!(draft.http.auth.kind, AuthKind::Bearer);
    assert_eq!(draft.http.auth.token, "tok-123");
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(header_value(&main.headers, "Authorization"), Some("Bearer tok-123"));
    assert!(main.template_curl.contains("--oauth2-bearer 'tok-123'"));
}

#[test]
fn duplicate_auth_flags_last_one_wins_and_parameters_are_classified() {
    let input = r#"curl 'http://127.0.0.1:18081/t' -u 'alice:pw' --oauth2-bearer 'tok'"#;
    let draft = assert_matches_old(input);
    assert_eq!(draft.http.auth.kind, AuthKind::Bearer);
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(header_value(&main.headers, "Authorization"), Some("Bearer tok"));
    let parsed = parse_curl_to_draft(input);
    let u = parsed.params.iter().find(|p| p.flag == "-u").expect("-u param");
    assert_eq!(u.kind, CurlParamKind::Ignored);
    assert!(u.detail.contains("后续"));
    let bearer = parsed
        .params
        .iter()
        .find(|p| p.flag == "--oauth2-bearer")
        .expect("bearer param");
    assert_eq!(bearer.kind, CurlParamKind::Applied);
}

#[test]
fn explicit_authorization_header_wins_over_auth_shortcut() {
    let input = r#"curl 'http://127.0.0.1:18081/t' -u 'alice:pw' -H 'Authorization: Custom xyz'"#;
    let draft = assert_matches_old(input);
    // 草稿仍识别出快捷配置，但预览/导出以显式头为准
    assert_eq!(draft.http.auth.kind, AuthKind::Basic);
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(header_value(&main.headers, "Authorization"), Some("Custom xyz"));
    assert_eq!(main.headers.len(), 1);
    let auth_plan = main
        .header_plan
        .iter()
        .find(|row| row.row_id.is_none() && row.name == "Authorization")
        .expect("auth plan");
    assert_eq!(auth_plan.action, HeaderAction::Ignored);
    assert!(auth_plan.reason.contains("显式"));
    assert!(!main.template_curl.contains("-u "));
    assert!(!main.actual_curl.contains("-u "));

    // 导出再导入后语义保持一致
    semantic_compare(&main, &reimport_actual(&main).main.expect("main"), "actual");
    let from_template = parse_curl_to_draft(&main.template_curl);
    assert!(from_template.errors.is_empty(), "{:#?}", from_template.errors);
    let template_main = preview_ok(&from_template.draft, &empty_context());
    semantic_compare(&main, &template_main, "template");
}

#[test]
fn manual_auth_shortcuts_and_custom_header() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/auth".to_string();
    draft.http.auth.kind = AuthKind::Bearer;
    draft.http.auth.token = "{{token}}".to_string();
    let context = VariableContext::current(vec![global("token", "abc def")], vec![], None, None);
    let main = preview_ok(&draft, &context);
    // Header 值不编码
    assert_eq!(header_value(&main.headers, "Authorization"), Some("Bearer abc def"));
    assert!(main.template_curl.contains("--oauth2-bearer '{{token}}'"));
    assert!(!main.actual_curl.contains("{{"));

    let mut custom = default_request_draft();
    custom.http.url = "http://127.0.0.1:18081/auth".to_string();
    custom.http.auth.kind = AuthKind::Custom;
    custom.http.auth.custom_header_name = "X-Api-Key".to_string();
    custom.http.auth.custom_header_value = "{{key}}".to_string();
    let context = VariableContext::current(vec![global("key", "k-1")], vec![], None, None);
    let main = preview_ok(&custom, &context);
    assert_eq!(header_value(&main.headers, "X-Api-Key"), Some("k-1"));
    assert!(main.template_curl.contains("-H 'X-Api-Key: {{key}}'"));

    // 空的自定义认证头名称 → 错误
    let mut broken = custom.clone();
    broken.http.auth.custom_header_name = "  ".to_string();
    let preview = preview_draft(&broken, &empty_context());
    assert!(!preview.ok);
    assert!(preview.errors.iter().any(|e| e.code == "AUTH_HEADER_NAME_REQUIRED"));

    // 自定义认证头与显式同名头冲突时显式优先
    custom.http.headers.push(KeyValueRow::new("h1", "X-Api-Key", "explicit"));
    let main = preview_ok(&custom, &context);
    assert_eq!(header_value(&main.headers, "X-Api-Key"), Some("explicit"));
    assert_eq!(main.headers.len(), 1);
}

// ---------------------------------------------------------------------------
// 5. Body：JSON 类型/嵌套、raw、form、空正文与非 JSON
// ---------------------------------------------------------------------------

#[test]
fn json_body_variables_are_typed_outside_strings_and_escaped_inside() {
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "http://127.0.0.1:18081/json".to_string();
    draft.http.headers.push(KeyValueRow::new("h1", "Content-Type", "application/json"));
    draft.http.body.kind = BodyKind::Json;
    draft.http.body.text = r#"{"n": {{num}}, "b": {{flag}}, "s": "{{name}}", "obj": {{obj}}, "arr": [{{num}}, 2], "literal": "\{{keep}}", "q": "a\"b"}"#.to_string();
    let context = VariableContext::current(
        vec![
            var(VariableScope::Global, "num", "42", VariableType::Number),
            var(VariableScope::Global, "flag", "true", VariableType::Boolean),
            var(VariableScope::Global, "name", "a\"b\\c\nline", VariableType::String),
            var(VariableScope::Global, "obj", r#"{"x":[1,true,null]}"#, VariableType::Json),
        ],
        vec![],
        None,
        None,
    );
    let main = preview_ok(&draft, &context);
    let body_text = main.body.as_deref().expect("body");
    let body: Json = serde_json::from_str(body_text).expect("valid JSON after expansion");
    assert_eq!(body["n"], json!(42));
    assert!(body["n"].is_number());
    assert_eq!(body["b"], json!(true));
    assert!(body["b"].is_boolean());
    assert_eq!(body["s"], json!("a\"b\\c\nline"));
    assert_eq!(body["obj"], json!({"x": [1, true, null]}));
    assert_eq!(body["arr"], json!([42, 2]));
    assert_eq!(body["literal"], json!("{{keep}}"));
    assert_eq!(body["q"], json!("a\"b"));
    // 未定义 keep；字面量 `\{{keep}}` 不应触发缺失错误
    assert!(!main
        .header_plan
        .iter()
        .any(|row| row.reason.contains("keep")));
    assert_eq!(main.headers.len(), 1);
}

#[test]
fn json_body_type_errors_are_located_at_field() {
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "http://127.0.0.1:18081/json".to_string();
    draft.http.body.kind = BodyKind::Json;
    draft.http.body.text = r#"{"n": {{num}}, "b": {{flag}}, "j": {{obj}}}"#.to_string();
    let context = VariableContext::current(
        vec![
            var(VariableScope::Global, "num", "abc", VariableType::Number),
            var(VariableScope::Global, "flag", "yes", VariableType::Boolean),
            var(VariableScope::Global, "obj", "{bad", VariableType::Json),
        ],
        vec![],
        None,
        None,
    );
    let preview = preview_draft(&draft, &context);
    assert!(!preview.ok);
    let codes: Vec<&str> = preview.errors.iter().map(|e| e.code.as_str()).collect();
    assert_eq!(codes.iter().filter(|code| **code == "VARIABLE_TYPE").count(), 3, "{:#?}", preview.errors);
    for issue in &preview.errors {
        assert_eq!(issue.field, "http.body.text");
    }
}

#[test]
fn json_body_string_type_outside_strings_is_quoted_and_escaped() {
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "http://127.0.0.1:18081/json".to_string();
    draft.http.headers.push(KeyValueRow::new("h1", "Content-Type", "application/json"));
    draft.http.body.kind = BodyKind::Json;
    draft.http.body.text = r#"{"v": {{v}}}"#.to_string();
    let context = VariableContext::current(
        vec![var(VariableScope::Global, "v", "a\"b\\c\n", VariableType::String)],
        vec![],
        None,
        None,
    );
    let main = preview_ok(&draft, &context);
    let body: Json = serde_json::from_str(main.body.as_deref().unwrap()).expect("json");
    assert_eq!(body["v"], json!("a\"b\\c\n"));
}

#[test]
fn number_variables_emit_valid_json_numbers() {
    // f64 可解析但非 JSON 数字语法的值（01/+1/1./.5）必须规范化成合法 JSON 数字，
    // 已合法的原文（42、1e3、-0）原样保留，避免 42 变成 42.0 之类的形态漂移。
    let cases = [
        ("01", "1"),
        ("+1", "1"),
        ("1.", "1"),
        (".5", "0.5"),
        ("42", "42"),
        ("1e3", "1e3"),
        ("-0", "-0"),
    ];
    for (raw, expected) in cases {
        let mut draft = default_request_draft();
        draft.http.method = "POST".to_string();
        draft.http.url = "http://127.0.0.1:18081/json".to_string();
        draft.http.headers.push(KeyValueRow::new("h1", "Content-Type", "application/json"));
        draft.http.body.kind = BodyKind::Json;
        draft.http.body.text = r#"{"n": {{n}}}"#.to_string();
        let context = VariableContext::current(
            vec![var(VariableScope::Global, "n", raw, VariableType::Number)],
            vec![],
            None,
            None,
        );
        let main = preview_ok(&draft, &context);
        let body = main.body.expect("body");
        assert_eq!(body, format!("{{\"n\": {expected}}}"), "number input {raw}");
        assert!(
            serde_json::from_str::<Json>(&body).is_ok(),
            "rendered body must be valid JSON for {raw}: {body}"
        );
    }
}

#[test]
fn invalid_json_after_placeholder_expansion_blocks_send() {
    // 实际插入变量后 JSON 仍不合法：必须是 error（阻止发送），不能只落 warning。
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "http://127.0.0.1:18081/json".to_string();
    draft.http.body.kind = BodyKind::Json;
    draft.http.body.text = r#"{"n": {{n}}"#.to_string();
    let context = VariableContext::current(
        vec![var(VariableScope::Global, "n", "7", VariableType::Number)],
        vec![],
        None,
        None,
    );
    let preview = preview_draft(&draft, &context);
    assert!(!preview.ok);
    assert!(
        preview
            .errors
            .iter()
            .any(|issue| issue.code == "JSON_INVALID" && issue.field == "http.body.text"),
        "{:#?}",
        preview.errors
    );
    assert!(
        !preview.warnings.iter().any(|issue| issue.code == "JSON_INVALID"),
        "should be reported as error, not warning: {:#?}",
        preview.warnings
    );

    // 没有任何占位符的坏 JSON 仍保持旧行为（warning），避免破坏 --json 旧语义。
    let mut plain = default_request_draft();
    plain.http.method = "POST".to_string();
    plain.http.url = "http://127.0.0.1:18081/json".to_string();
    plain.http.body.kind = BodyKind::Json;
    plain.http.body.text = r#"{"a":1,}"#.to_string();
    let preview = preview_draft(&plain, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    assert!(preview.warnings.iter().any(|issue| issue.code == "JSON_INVALID"));
}

#[test]
fn variable_fanout_is_bounded_by_output_budget() {
    // 20 层深度内的 fan-out：v(i) 引用 v(i-1) 十次。没有输出预算时 10^12 会直接打爆内存。
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "http://127.0.0.1:18081/fanout".to_string();
    draft.http.body.kind = BodyKind::Raw;
    let levels = 12usize;
    draft.http.variables.push(DraftVariable {
        id: "v0".to_string(),
        name: "v0".to_string(),
        value: "0123456789".to_string(),
        r#type: VariableType::String,
        enabled: true,
    });
    for level in 1..=levels {
        draft.http.variables.push(DraftVariable {
            id: format!("v{level}"),
            name: format!("v{level}"),
            value: format!("{{{{v{}}}}}", level - 1).repeat(10),
            r#type: VariableType::String,
            enabled: true,
        });
    }
    draft.http.body.text = format!("{{{{v{levels}}}}}");

    let started = std::time::Instant::now();
    let preview = preview_draft(&draft, &VariableContext::default());
    let elapsed = started.elapsed();
    assert!(!preview.ok, "fan-out must fail instead of expanding to gigabytes");
    assert!(
        preview.errors.iter().any(|issue| issue.code == "VARIABLE_TOO_LARGE"),
        "{:#?}",
        preview.errors
    );
    assert_eq!(
        preview.errors.iter().filter(|issue| issue.code == "VARIABLE_TOO_LARGE").count(),
        1,
        "budget error should be reported once: {:#?}",
        preview.errors
    );
    let body_len = preview
        .main
        .as_ref()
        .and_then(|main| main.body.as_ref())
        .map(|body| body.len())
        .unwrap_or(0);
    assert!(
        body_len <= 4 * 1024 * 1024 + 4096,
        "partial output must stay near the 4MiB budget, got {body_len}"
    );
    assert!(elapsed.as_secs() < 20, "fan-out must abort quickly, took {elapsed:?}");

    // 预算按请求隔离：下一个普通预览仍可正常展开。
    let mut simple = default_request_draft();
    simple.http.method = "POST".to_string();
    simple.http.url = "http://127.0.0.1:18081/x".to_string();
    simple.http.body.kind = BodyKind::Raw;
    simple.http.body.text = "hi {{name}}".to_string();
    let context = VariableContext::current(
        vec![var(VariableScope::Global, "name", "there", VariableType::String)],
        vec![],
        None,
        None,
    );
    assert_eq!(preview_ok(&simple, &context).body.as_deref(), Some("hi there"));
}

#[test]
fn raw_body_is_substituted_verbatim_and_can_be_empty() {
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "http://127.0.0.1:18081/raw".to_string();
    draft.http.body.kind = BodyKind::Raw;
    draft.http.body.text = "prefix {{v}} suffix".to_string();
    let context = VariableContext::current(
        vec![global("v", "a b&c=\"d\"\nline")],
        vec![],
        None,
        None,
    );
    let main = preview_ok(&draft, &context);
    assert_eq!(
        main.body.as_deref(),
        Some("prefix a b&c=\"d\"\nline suffix"),
        "raw body 原样替换，不做转义/编码"
    );
    // raw 正文没有 Content-Type → 旧规则补表单类型（并在导出 warnings 里说明）
    assert_eq!(
        header_value(&main.headers, "Content-Type"),
        Some("application/x-www-form-urlencoded")
    );

    let mut empty = default_request_draft();
    empty.http.method = "POST".to_string();
    empty.http.url = "http://127.0.0.1:18081/raw".to_string();
    empty.http.body.kind = BodyKind::Raw;
    empty.http.body.text = String::new();
    let main = preview_ok(&empty, &empty_context());
    assert_eq!(main.body.as_deref(), Some(""), "空字符串正文 ≠ 无正文");
    assert!(main.actual_curl.contains("--data-raw ''"));
    let re = reimport_actual(&main).main.expect("main");
    assert_eq!(re.body.as_deref(), Some(""));
    assert_eq!(re.method, "POST");

    let mut none = default_request_draft();
    none.http.url = "http://127.0.0.1:18081/raw".to_string();
    let main = preview_ok(&none, &empty_context());
    assert_eq!(main.body, None);
    assert_eq!(main.method, "GET");
    assert!(header_value(&main.headers, "Content-Type").is_none());
}

#[test]
fn json_flag_and_data_raw_materialize_old_implicit_headers() {
    // --json：旧规则补 Content-Type 与 Accept
    let json_flag = r#"curl 'http://127.0.0.1:18081/j' --json '{"a":1}'"#;
    let draft = assert_matches_old(json_flag);
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(header_value(&main.headers, "Content-Type"), Some("application/json"));
    assert_eq!(header_value(&main.headers, "Accept"), Some("application/json"));
    assert!(main
        .header_plan
        .iter()
        .any(|row| row.action == HeaderAction::Implicit && row.name == "Content-Type"));

    // 显式 Accept 时不再补充
    let with_accept = r#"curl 'http://127.0.0.1:18081/j' --json '{"a":1}' -H 'Accept: text/plain'"#;
    let draft = assert_matches_old(with_accept);
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(header_value(&main.headers, "Accept"), Some("text/plain"));
    assert_eq!(header_value(&main.headers, "Content-Type"), Some("application/json"));
    assert_eq!(main.headers.len(), 2);

    // -d 的 JSON 正文：旧规则补的是表单 Content-Type，且不补 Accept
    let data_json = r#"curl 'http://127.0.0.1:18081/j' -d '{"a":1}'"#;
    let draft = assert_matches_old(data_json);
    assert_eq!(draft.http.body.kind, BodyKind::Json);
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(
        header_value(&main.headers, "Content-Type"),
        Some("application/x-www-form-urlencoded")
    );
    assert!(header_value(&main.headers, "Accept").is_none());

    // 显式 JSON Content-Type：不补任何东西
    let explicit = r#"curl 'http://127.0.0.1:18081/j' -d '{"a":1}' -H 'Content-Type: application/json'"#;
    let draft = assert_matches_old(explicit);
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(main.headers.len(), 1);
    assert_eq!(header_value(&main.headers, "Content-Type"), Some("application/json"));
}

#[test]
fn form_body_encoding_and_template_roundtrip() {
    let input = r#"curl 'http://127.0.0.1:18081/form' --data-urlencode 'q=a b' --data-urlencode 'x=1+2' -H 'X-A: 1'"#;
    let draft = assert_matches_old(input);
    assert_eq!(draft.http.body.kind, BodyKind::Form);
    assert_eq!(draft.http.body.form.len(), 2);
    assert_eq!(draft.http.body.form[0].name, "q");
    assert_eq!(draft.http.body.form[0].value, "a b");
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(main.body.as_deref(), Some("q=a%20b&x=1%2B2"));
    assert_eq!(
        header_value(&main.headers, "Content-Type"),
        Some("application/x-www-form-urlencoded")
    );

    // 变量：表单值编码一次；模板保留占位符
    let mut with_var = draft.clone();
    with_var.http.body.form.push(KeyValueRow::new("f9", "token", "{{token}}"));
    let context = VariableContext::current(vec![global("token", "a b&c")], vec![], None, None);
    let main = preview_ok(&with_var, &context);
    assert_eq!(main.body.as_deref(), Some("q=a%20b&x=1%2B2&token=a%20b%26c"));
    assert!(main.template_curl.contains("token={{token}}"));
    // 模板再导入 + 同上下文 → 语义一致
    let parsed = parse_curl_to_draft(&main.template_curl);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    let reimported = preview_ok(&parsed.draft, &context);
    semantic_compare(&main, &reimported, "form template");
    // 实际 cURL 再导入（无需变量上下文）语义一致
    semantic_compare(&main, &reimport_actual(&main).main.expect("main"), "form actual");

    // 禁用一个表单行 → 不发送，其他保留
    let mut edited = with_var.clone();
    edited.http.body.form[0].enabled = false;
    let main = preview_ok(&edited, &context);
    assert_eq!(main.body.as_deref(), Some("x=1%2B2&token=a%20b%26c"));
}

#[test]
fn nameless_data_urlencode_template_roundtrip_preserves_leading_equals() {
    // `--data-urlencode '=a=b'` 的语义是「把 a=b 整体作为值编码」→ a%3Db。
    // 模板若导出成 'a=b'，再导入会被解析为 name=a/value=b，正文静默变成 a=b。
    let input = r#"curl 'http://127.0.0.1:18081/form' --data-urlencode '=a=b'"#;
    let draft = assert_matches_old(input);
    assert_eq!(draft.http.body.kind, BodyKind::Form);
    let row = &draft.http.body.form[0];
    assert_eq!(row.name, "");
    assert_eq!(row.has_equals, Some(false));
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(main.body.as_deref(), Some("a%3Db"));
    assert!(
        main.template_curl.contains("--data-urlencode '=a=b'"),
        "template must keep the leading '=': {}",
        main.template_curl
    );
    // 该行能无损往返，不应再报「名称为空且含等号」的丢失警告。
    let preview = preview_draft(&draft, &empty_context());
    assert!(
        !preview.warnings.iter().any(|issue| issue.code == "CURL_EXPORT_FORM"),
        "{:#?}",
        preview.warnings
    );
    let parsed = parse_curl_to_draft(&main.template_curl);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    let reimported = preview_ok(&parsed.draft, &empty_context());
    assert_eq!(reimported.body.as_deref(), Some("a%3Db"));
    assert_eq!(parsed.draft.http.body.form[0].name, "");

    // 名称为空但 has_equals=true 的行（实际会发 `=value`）仍无法用 --data-urlencode
    // 无损表达，继续给出 CURL_EXPORT_FORM 警告。
    let mut manual = default_request_draft();
    manual.http.method = "POST".to_string();
    manual.http.url = "http://127.0.0.1:18081/form".to_string();
    manual.http.body.kind = BodyKind::Form;
    manual.http.body.form.push(KeyValueRow {
        id: "f1".to_string(),
        name: String::new(),
        value: "x".to_string(),
        enabled: true,
        raw: None,
        has_equals: Some(true),
        source: None,
    });
    let preview = preview_draft(&manual, &empty_context());
    assert!(preview.warnings.iter().any(|issue| issue.code == "CURL_EXPORT_FORM"));
}

#[test]
fn get_mode_moves_data_to_query() {
    let input = r#"curl -G 'http://127.0.0.1:18081/search?z=0' -d 'a=1' -d 'b=hello world' --data-urlencode 'q=中文 x' -H 'X-A: 1'"#;
    let draft = assert_matches_old(input);
    assert_eq!(draft.http.body.kind, BodyKind::None);
    assert_eq!(
        preview_ok(&draft, &empty_context()).body,
        None,
        "-G 不发送正文"
    );
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(
        main.url,
        "http://127.0.0.1:18081/search?z=0&a=1&b=hello%20world&q=%E4%B8%AD%E6%96%87%20x"
    );
}

// ---------------------------------------------------------------------------
// 6. 解析失败：保留 draft/原文、不 panic、不读文件
// ---------------------------------------------------------------------------

#[test]
fn unclosed_quote_returns_best_effort_draft_and_error() {
    let input = "curl 'http://127.0.0.1:18081/users/42?tag=a -H 'X-A: 1'";
    let parsed = parse_curl_to_draft(input);
    assert!(!parsed.errors.is_empty());
    assert_eq!(parsed.errors[0].code, "CURL_TOKENIZE");
    assert_eq!(parsed.draft.http.raw_curl.as_deref(), Some(input));
    assert_eq!(parsed.draft.http.method, "GET");
    assert!(
        parsed.draft.http.url.starts_with("http://127.0.0.1:18081/users/42"),
        "best-effort url: {:?}",
        parsed.draft.http.url
    );
    // 调用方必须检查 ParseDraftResult.errors；只对 draft 调 preview 时无法知道解析曾失败。
    // 这里只要求不 panic、不把失败文本吞掉。
    let _ = preview_draft(&parsed.draft, &empty_context());
}

#[test]
fn multiple_urls_and_missing_url_report_errors_but_keep_first_url() {
    let input = "curl 'http://127.0.0.1:18081/a' 'http://127.0.0.1:18081/b'";
    let parsed = parse_curl_to_draft(input);
    assert!(!parsed.errors.is_empty());
    assert!(parsed
        .errors
        .iter()
        .any(|error| error.code == "CURL_MULTIPLE_URL"));
    assert_eq!(parsed.draft.http.url, "http://127.0.0.1:18081/a");
    assert!(parsed
        .params
        .iter()
        .any(|param| param.flag == "URL" && param.kind == CurlParamKind::Rejected));

    let no_url = parse_curl_to_draft("curl -H 'X-A: 1'");
    assert!(!no_url.errors.is_empty());
    assert!(no_url.errors.iter().any(|error| error.code == "CURL_NO_URL"));

    let empty = parse_curl_to_draft("   ");
    assert_eq!(empty.errors[0].code, "CURL_EMPTY");
    assert_eq!(empty.draft.http.method, "GET");
}

#[test]
fn rejected_flags_and_file_references_do_not_read_files() {
    let cases = [
        ("curl 'http://127.0.0.1:18081/t' -F 'file=@C:/Windows/win.ini'", "CURL_UNSUPPORTED_PARAM", "-F"),
        ("curl 'http://127.0.0.1:18081/t' -d '@C:/Windows/win.ini'", "CURL_FILE_REFERENCE", "-d"),
        ("curl 'http://127.0.0.1:18081/t' --data-binary '@secret.txt'", "CURL_FILE_REFERENCE", "--data-binary"),
        ("curl 'http://127.0.0.1:18081/t' --json '@secret.json'", "CURL_FILE_REFERENCE", "--json"),
        ("curl 'http://127.0.0.1:18081/t' --data-urlencode 'q@secret.txt'", "CURL_FILE_REFERENCE", "--data-urlencode"),
        ("curl 'http://127.0.0.1:18081/t' -b 'cookies.txt'", "CURL_COOKIE_FILE", "-b"),
        ("curl 'http://127.0.0.1:18081/t' -T 'upload.bin'", "CURL_UNSUPPORTED_PARAM", "-T"),
        ("curl 'http://127.0.0.1:18081/t' --definitely-not-a-flag", "CURL_UNSUPPORTED_PARAM", "--definitely-not-a-flag"),
        ("curl 'http://127.0.0.1:18081/t' -E 'ca.pem'", "CURL_UNSUPPORTED_PARAM", "-E"),
    ];
    for (input, code, flag) in cases {
        let parsed = parse_curl_to_draft(input);
        assert!(
            parsed.errors.iter().any(|error| error.code == code),
            "expected {code} for {input}: {:#?}",
            parsed.errors
        );
        assert!(
            parsed.params.iter().any(|param| param.flag == flag && param.kind == CurlParamKind::Rejected),
            "expected rejected param {flag} for {input}: {:#?}",
            parsed.params
        );
        assert_eq!(parsed.draft.http.raw_curl.as_deref(), Some(input));
        assert_eq!(parsed.draft.http.url, "http://127.0.0.1:18081/t");
        // 失败草稿仍可交给预览做 best-effort 展示（不 panic）；是否发送必须由调用方依据
        // ParseDraftResult.errors 阻止，草稿本身不携带“解析曾失败”的标记。
        let _ = preview_draft(&parsed.draft, &empty_context());
    }
}

#[test]
fn invalid_values_are_reported_without_panicking() {
    let cases = [
        ("curl 'http://127.0.0.1:18081/t' -H 'BrokenHeader'", "CURL_INVALID_HEADER"),
        ("curl 'http://127.0.0.1:18081/t' -m abc", "CURL_INVALID_TIMEOUT"),
        ("curl 'http://127.0.0.1:18081/t' -x 'socks5://127.0.0.1:1080'", "CURL_INVALID_PROXY"),
        ("curl 'http://127.0.0.1:18081/t' --proto ftp", "CURL_INVALID_PROTOCOL"),
        ("curl 'http://127.0.0.1:18081/t' -U 'u:p'", "CURL_PROXY_USER_WITHOUT_PROXY"),
        ("curl 'http://127.0.0.1:18081/t' --noproxy 'example.com'", "CURL_UNSUPPORTED_NOPROXY"),
        ("curl 'http://127.0.0.1:18081/t' --header", "CURL_MISSING_VALUE"),
        ("curl 'http://127.0.0.1:18081/t' -X GET -d 'x=1'", "CURL_PARSE"),
        ("curl -G --json '{}' 'http://127.0.0.1:18081/t'", "CURL_GET_JSON"),
        ("curl --bogus 'http://127.0.0.1:18081/t'", "CURL_UNSUPPORTED_PARAM"),
    ];
    for (input, code) in cases {
        let parsed = parse_curl_to_draft(input);
        assert!(
            parsed.errors.iter().any(|error| error.code == code),
            "expected {code} for {input}: {:#?}",
            parsed.errors
        );
    }
}

// ---------------------------------------------------------------------------
// 7. Windows CMD 续行/转义 与 Bash 续行
// ---------------------------------------------------------------------------

#[test]
fn windows_cmd_continuation_and_quote_escapes_parse_like_old_parser() {
    let cmd = "curl \"http://127.0.0.1:18081/users/42?tag=a&tag=b\" ^\r\n  -H \"Content-Type: application/json\" ^\r\n  -H \"Authorization: Bearer demo-token\" ^\r\n  --data-raw \"{\\\"userId\\\":42,\\\"profile\\\":{\\\"name\\\":\\\"张三\\\",\\\"enabled\\\":true}}\"";
    let normalized = normalize_curl_input(cmd);
    let old = parse_curl_command(&normalized).expect("old parser accepts normalized CMD");
    assert_eq!(old.url, "http://127.0.0.1:18081/users/42?tag=a&tag=b");
    assert_eq!(old.method, "POST");
    let parsed = parse_curl_to_draft(cmd);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(parsed.draft.http.raw_curl.as_deref(), Some(cmd));
    assert_eq!(parsed.draft.http.query.len(), 2);
    assert_eq!(parsed.draft.http.headers.len(), 2);
    assert_eq!(parsed.draft.http.body.kind, BodyKind::Json);
    let body: Json = serde_json::from_str(&parsed.draft.http.body.text).expect("JSON from CMD");
    assert_eq!(body["userId"], json!(42));
    assert_eq!(body["profile"]["name"], json!("张三"));
    assert_matches_old(cmd);
}

#[test]
fn windows_cmd_caret_escaping_outside_quotes_is_supported() {
    let cmd = "curl http://127.0.0.1:18081/a^&b=1 ^\r\n  -H \"X-A: one\" ^\r\n  -d \"x=1\"";
    let normalized = normalize_curl_input(cmd);
    assert_eq!(
        tokenize_curl(&normalized).expect("normalized CMD tokenizes"),
        vec![
            "curl",
            "http://127.0.0.1:18081/a&b=1",
            "-H",
            "X-A: one",
            "-d",
            "x=1"
        ]
    );
    let old = parse_curl_command(&normalized).expect("old parser accepts normalized");
    assert_eq!(old.url, "http://127.0.0.1:18081/a&b=1");
    let parsed = parse_curl_to_draft(cmd);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_matches_old(cmd);
}

#[test]
fn windows_cmd_chrome_copy_as_curl_cmd_keeps_json_body_intact() {
    // 真实 Chrome/Edge「Copy as cURL (cmd)」格式：参数用 ^" 包裹，内部引号写成 ^"^"，
    // JSON 花括号写成 ^{ ^}，续行为行尾 ^。旧实现会把 ^" 剥成普通引号后被 Bash 词法器
    // 吃掉，body 静默变成 {foo:bar}。
    let cmd = r#"curl ^"http://127.0.0.1:18081/users/42^" ^
  -H ^"Content-Type: application/json^" ^
  --data-raw ^"^{^"^"foo^"^":^"^"bar^"^",^"^"n^"^":1^}^" ^
  --compressed"#;
    let normalized = normalize_curl_input(cmd);
    assert_eq!(
        tokenize_curl(&normalized).expect("Chrome cmd tokens"),
        vec![
            "curl",
            "http://127.0.0.1:18081/users/42",
            "-H",
            "Content-Type: application/json",
            "--data-raw",
            r#"{"foo":"bar","n":1}"#,
            "--compressed"
        ]
    );
    let parsed = parse_curl_to_draft(cmd);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(parsed.draft.http.method, "POST");
    assert_eq!(parsed.draft.http.url, "http://127.0.0.1:18081/users/42");
    assert_eq!(parsed.draft.http.body.kind, BodyKind::Json);
    assert_eq!(parsed.draft.http.body.text, r#"{"foo":"bar","n":1}"#);
    let main = preview_ok(&parsed.draft, &empty_context());
    assert_eq!(main.body.as_deref(), Some(r#"{"foo":"bar","n":1}"#));
    assert_eq!(header_value(&main.headers, "Content-Type"), Some("application/json"));
    assert_matches_old(cmd);

    // 带空格、! 与撇号的正文：空格在 ^" 引号内保留，! 被脱字符转义，撇号原样。
    let cmd = r#"curl ^"http://127.0.0.1:18081/users/42^" ^
  -H ^"Content-Type: application/json^" ^
  --data-raw ^"^{^"^"msg^"^":^"^"hello world^! it's^"^"^}^""#;
    let parsed = parse_curl_to_draft(cmd);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(
        parsed.draft.http.body.text,
        r#"{"msg":"hello world! it's"}"#
    );
    assert_matches_old(cmd);
}

#[test]
fn windows_cmd_single_line_caret_escapes_are_recognized() {
    // 单行、无续行：^" 包裹的参数仍按 CMD 解析，而不是被当成 Bash 引号剥掉。
    let quoted = r#"curl ^"http://127.0.0.1:18081/x^" -H ^"X-A: one^" -d ^"a=1^""#;
    let parsed = parse_curl_to_draft(quoted);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(parsed.draft.http.url, "http://127.0.0.1:18081/x");
    assert_eq!(parsed.draft.http.method, "POST");
    assert_eq!(parsed.draft.http.headers[0].name, "X-A");
    assert_eq!(parsed.draft.http.headers[0].value, "one");
    assert_eq!(parsed.draft.http.body.text, "a=1");
    assert_matches_old(quoted);

    // 单行 ^&：与已有 CMD 测试相同的脱字符转义，只是没有 ^ 续行。
    let escaped = r#"curl http://127.0.0.1:18081/a^&b=1 -H "X-A: one""#;
    let parsed = parse_curl_to_draft(escaped);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(parsed.draft.http.url, "http://127.0.0.1:18081/a&b=1");
    assert_matches_old(escaped);

    // Bash 单引号里的 ^& 是字面量，不能被误当成 CMD 转义。
    let bash = r#"curl 'http://127.0.0.1:18081/a^&b=1'"#;
    let parsed = parse_curl_to_draft(bash);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(parsed.draft.http.url, "http://127.0.0.1:18081/a^&b=1");
}

#[test]
fn bash_backslash_continuation_still_works_with_crlf() {
    let bash = "curl 'http://127.0.0.1:18081/bash?x=1' \\\r\n  -H 'X-A: 1' \\\n  -d 'a=1'";
    let draft = assert_matches_old(bash);
    assert_eq!(draft.http.headers[0].value, "1");
    assert_eq!(draft.http.body.kind, BodyKind::Raw);
    let parsed = parse_curl_to_draft(bash);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
}

// ---------------------------------------------------------------------------
// 8. 旧解析器对照表（覆盖常见映射参数）
// ---------------------------------------------------------------------------

#[test]
fn common_commands_match_old_parser_semantics() {
    let cases = [
        "curl 'http://127.0.0.1:18081/simple'",
        "curl -sS -o /dev/null -w '%{http_code}' 'http://127.0.0.1:18081/quiet'",
        "curl -X POST 'http://127.0.0.1:18081/x' -H 'X-A: 1' -H 'X-A: 2' -d 'a=1'",
        "curl -XPOST 'http://127.0.0.1:18081/x' -H'X-A: 1' -d'a=1'",
        "curl --request=PUT --header='X-A: 1' --data-raw='{\"a\":1}' 'http://127.0.0.1:18081/x'",
        "curl --url 'http://127.0.0.1:18081/x?a=1' --url-query 'b=2' --url-query '+c=a b'",
        "curl -G -d 'a=1' -d 'b=2' 'http://127.0.0.1:18081/x?z=0'",
        "curl -G -d 'a=1' -d '' 'http://127.0.0.1:18081/x'",
        "curl -u alice:pw --oauth2-bearer tok 'http://127.0.0.1:18081/x'",
        "curl -m 2.5 --connect-timeout 1 'http://127.0.0.1:18081/x'",
        "curl --max-time 0 'http://127.0.0.1:18081/x'",
        "curl -k -L 'http://127.0.0.1:18081/x'",
        "curl --no-insecure --no-location 'http://127.0.0.1:18081/x'",
        "curl --location-trusted --insecure 'http://127.0.0.1:18081/x'",
        "curl -x 'http://u:p@127.0.0.1:8888' 'http://127.0.0.1:18081/x'",
        "curl -x '127.0.0.1:8888' -U 'u:p' 'http://127.0.0.1:18081/x'",
        "curl --noproxy '*' -x 'http://127.0.0.1:8888' 'http://127.0.0.1:18081/x'",
        "curl -A 'Agent X' -e 'http://ref' -r '0-10' 'http://127.0.0.1:18081/x'",
        "curl -A 'a' -A 'b' 'http://127.0.0.1:18081/x'",
        "curl -A 'a' -H 'User-Agent: b' 'http://127.0.0.1:18081/x'",
        "curl -e ref -H 'Referer: b' 'http://127.0.0.1:18081/x'",
        "curl --json '{\"a\":1}' 'http://127.0.0.1:18081/x'",
        "curl --json '{\"a\":1}' -H 'Accept: text/plain' 'http://127.0.0.1:18081/x'",
        "curl --data-urlencode 'q=a b' --data-urlencode 'x=1+2' 'http://127.0.0.1:18081/x'",
        "curl --data-urlencode 'a b' 'http://127.0.0.1:18081/x'",
        "curl --data-raw '{\"a\":1}' -H 'Content-Type: application/json' 'http://127.0.0.1:18081/x'",
        "curl -d '' 'http://127.0.0.1:18081/x'",
        "curl -b 'a=1; b=2' -b 'c=3' 'http://127.0.0.1:18081/x'",
        "curl -H 'Cookie: a=1; b=2' -b 'c=3; d=4' 'http://127.0.0.1:18081/x'",
        "curl -H 'X-Empty;' -H 'X-Trace: a:b' 'http://127.0.0.1:18081/x'",
        "curl 'http://127.0.0.1:18081/x?a=1&a=2&empty=&flag&plus=a+b&pct=%2B&cn=%E4%B8%AD%E6%96%87'",
        "curl 'http://127.0.0.1:18081/x?tag=a&tag=b#frag'",
        "curl 'http://127.0.0.1:18081/x?'",
        "curl --url-query 'a=1&b=2' 'http://127.0.0.1:18081/x?z=0'",
        "curl --proto http,https 'http://127.0.0.1:18081/x'",
        "curl --head 'http://127.0.0.1:18081/x'",
        "curl -I 'http://127.0.0.1:18081/x'",
        "curl 'http://127.0.0.1:18081/用户/42?q=中文' -H 'X-CN: 中文'",
        "curl -X post -H 'X-A: 1' -d 'x=1' 'http://127.0.0.1:18081/x'",
        "curl -G --data-urlencode 'q=a b' 'http://127.0.0.1:18081/x'",
        "curl --url 'http://127.0.0.1:18081/x' -X DELETE",
    ];
    for input in cases {
        assert_matches_old(input);
    }
}

// ---------------------------------------------------------------------------
// 9. 禁用项与预检/通知启用状态
// ---------------------------------------------------------------------------

#[test]
fn disabled_items_are_excluded_from_validation_and_export() {
    let mut draft = parse_ok(SAMPLE);
    draft.http.headers[0].enabled = false;
    draft.http.query[0].enabled = false;
    draft.http.cookies[0].enabled = false;
    draft.http.cookies[1].enabled = false;
    draft.http.body.kind = BodyKind::Form;
    draft.http.body.form = vec![
        KeyValueRow::new("f1", "a", "1"),
        KeyValueRow::new("f2", "b", "2"),
    ];
    draft.http.body.form[1].enabled = false;
    let main = preview_ok(&draft, &empty_context());
    assert!(header_value(&main.headers, "Content-Type").is_none());
    assert!(header_value(&main.headers, "Cookie").is_none());
    assert!(main.url.contains("tag=b") && !main.url.contains("tag=a"));
    assert_eq!(main.body.as_deref(), Some("a=1"));
    assert!(!main.template_curl.contains("Content-Type"));
    assert!(!main.template_curl.contains("sid=demo"));
    assert!(main.template_curl.contains("--data-urlencode 'a=1'"));
    assert!(!main.template_curl.contains("b=2"));
    // 禁用项在 headerPlan 中保留且标 ignored
    let ignored: Vec<&HeaderPlanRow> = main
        .header_plan
        .iter()
        .filter(|row| row.action == HeaderAction::Ignored)
        .collect();
    assert!(ignored.iter().any(|row| row.name == "Content-Type"));
    assert!(ignored.iter().any(|row| row.name == "sid"));
}

#[test]
fn disabled_precheck_and_notify_are_not_validated_until_enabled() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/main".to_string();
    let mut broken = default_http_draft();
    broken.url = "not a url".to_string();
    broken.method = "BAD METHOD".to_string();
    draft.precheck = Some(broken.clone());
    draft.notify = Some(broken);
    draft.precheck_enabled = false;
    draft.notify_enabled = false;
    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "disabled precheck/notify must not be validated: {:#?}", preview.errors);
    assert!(preview.precheck.is_none());
    assert!(preview.notify.is_none());

    draft.precheck_enabled = true;
    let preview = preview_draft(&draft, &empty_context());
    assert!(!preview.ok);
    assert!(preview
        .errors
        .iter()
        .any(|error| error.field.starts_with("precheck.")));
    assert!(preview.errors.iter().all(|error| !error.field.starts_with("notify.")));

    draft.notify_enabled = true;
    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.errors.iter().any(|error| error.field.starts_with("notify.")));

    // 启用通知但没有通知草稿 → 报错
    let mut missing = default_request_draft();
    missing.http.url = "http://127.0.0.1:18081/main".to_string();
    missing.notify_enabled = true;
    let preview = preview_draft(&missing, &empty_context());
    assert!(!preview.ok);
    assert!(preview.errors.iter().any(|error| error.code == "NOTIFY_REQUIRED"));
}

#[test]
fn enabled_precheck_without_request_is_ok_when_only_local_conditions() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/main".to_string();
    draft.precheck_enabled = true;
    draft.precheck = None;
    draft.conditions.weekdays = vec![1, 3, 5];
    draft.conditions.time_start = "09:00".to_string();
    draft.conditions.time_end = "18:00".to_string();
    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    assert!(preview.precheck.is_none());
}

// ---------------------------------------------------------------------------
// 10. 变量：优先级、快照、引用、转义、编码、错误定位
// ---------------------------------------------------------------------------

#[test]
fn variable_priority_request_over_environment_over_global() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/users/{{token}}".to_string();
    draft.http.headers.push(KeyValueRow::new("h1", "X-Token", "{{token}}"));
    draft.http.variables.push(DraftVariable {
        id: "v1".to_string(),
        name: "token".to_string(),
        value: "from-request".to_string(),
        r#type: VariableType::String,
        enabled: true,
    });
    let context = VariableContext::current(
        vec![global("token", "from-global"), global("unused", "secret")],
        vec![env_var("token", "from-env")],
        Some("env-1".to_string()),
        Some("测试环境".to_string()),
    );
    let preview = preview_draft(&draft, &context);
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(main.url, "http://127.0.0.1:18081/users/from-request");
    assert_eq!(header_value(&main.headers, "X-Token"), Some("from-request"));
    // 实际用到的变量与来源（只含被引用的 token，不含无关的 unused）
    assert_eq!(preview.variables.len(), 1);
    let used = &preview.variables[0];
    assert_eq!(used.name, "token");
    assert_eq!(used.value, "from-request");
    assert_eq!(used.scope, VariableScope::Request);
    assert_eq!(used.scope_id, None);
    assert_eq!(preview.variable_snapshot.entries, preview.variables);
    assert_eq!(preview.variable_snapshot.environment_id.as_deref(), Some("env-1"));
    assert_eq!(preview.variable_snapshot.environment_name.as_deref(), Some("测试环境"));
    assert!(preview.variable_snapshot.taken_at > 0);

    // 禁用请求变量 → 回退到环境
    draft.http.variables[0].enabled = false;
    let preview = preview_draft(&draft, &context);
    let main = preview.main.expect("main");
    assert_eq!(main.url, "http://127.0.0.1:18081/users/from-env");
    assert_eq!(preview.variables[0].scope, VariableScope::Environment);
    assert_eq!(preview.variables[0].scope_id.as_deref(), Some("env-1"));

    // 没有环境变量 → 回退到全局
    let no_env = VariableContext::current(
        vec![global("token", "from-global")],
        vec![],
        None,
        None,
    );
    let preview = preview_draft(&draft, &no_env);
    assert_eq!(
        preview.main.expect("main").url,
        "http://127.0.0.1:18081/users/from-global"
    );
    assert_eq!(preview.variables[0].scope, VariableScope::Global);
}

#[test]
fn snapshot_mode_uses_only_snapshot_entries_even_after_variables_change() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/users/{{token}}".to_string();
    draft.http.headers.push(KeyValueRow::new("h1", "X-Token", "{{token}}"));
    draft.http.variables.push(DraftVariable {
        id: "v1".to_string(),
        name: "token".to_string(),
        value: "current-request".to_string(),
        r#type: VariableType::String,
        enabled: true,
    });
    let snapshot = VariableSnapshot {
        environment_id: Some("env-old".to_string()),
        environment_name: Some("旧环境".to_string()),
        entries: vec![
            var(VariableScope::Global, "token", "old-global", VariableType::String),
            VariableEntry {
                scope: VariableScope::Environment,
                scope_id: Some("env-old".to_string()),
                name: "token".to_string(),
                value: "old-env".to_string(),
                r#type: VariableType::String,
            },
            VariableEntry {
                scope: VariableScope::Request,
                scope_id: None,
                name: "token".to_string(),
                value: "old-request".to_string(),
                r#type: VariableType::String,
            },
        ],
        taken_at: 1700000000000,
    };
    let context = VariableContext {
        global: vec![global("token", "current-global")],
        environment: vec![env_var("token", "current-env")],
        request: vec![],
        environment_id: Some("env-current".to_string()),
        environment_name: Some("当前环境".to_string()),
        snapshot: Some(snapshot),
    };
    let preview = preview_draft(&draft, &context);
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(main.url, "http://127.0.0.1:18081/users/old-request");
    assert_eq!(header_value(&main.headers, "X-Token"), Some("old-request"));
    assert_eq!(preview.variables.len(), 1);
    assert_eq!(preview.variables[0].scope, VariableScope::Request);
    assert_eq!(preview.variable_snapshot.taken_at, 1700000000000);
    assert_eq!(preview.variable_snapshot.environment_id.as_deref(), Some("env-old"));
    assert_eq!(preview.variable_snapshot.environment_name.as_deref(), Some("旧环境"));

    // 快照里只有环境值（历史里没有请求覆盖）→ 用环境值，而不是草稿当前值
    let env_only = VariableSnapshot {
        environment_id: Some("env-old".to_string()),
        environment_name: None,
        entries: vec![VariableEntry {
            scope: VariableScope::Environment,
            scope_id: None,
            name: "token".to_string(),
            value: "old-env-only".to_string(),
            r#type: VariableType::String,
        }],
        taken_at: 1,
    };
    let context = VariableContext {
        global: vec![global("token", "current-global")],
        environment: vec![],
        request: vec![global("token", "current-request-ctx")],
        environment_id: Some("env-current".to_string()),
        environment_name: None,
        snapshot: Some(env_only),
    };
    let preview = preview_draft(&draft, &context);
    let main = preview.main.expect("main");
    assert_eq!(main.url, "http://127.0.0.1:18081/users/old-env-only");
    assert_eq!(preview.variables[0].scope, VariableScope::Environment);
}

#[test]
fn resolve_variables_returns_effective_set_in_priority_order() {
    let mut draft = default_request_draft();
    draft.http.variables.push(DraftVariable {
        id: "r1".to_string(),
        name: "r".to_string(),
        value: "1".to_string(),
        r#type: VariableType::String,
        enabled: true,
    });
    draft.http.variables.push(DraftVariable {
        id: "r2".to_string(),
        name: "off".to_string(),
        value: "x".to_string(),
        r#type: VariableType::String,
        enabled: false,
    });
    let context = VariableContext::current(
        vec![global("g", "gv"), global("shared", "from-global")],
        vec![env_var("e", "ev"), env_var("shared", "from-env")],
        Some("env-1".to_string()),
        None,
    );
    let (entries, errors) = resolve_variables(&draft, &context);
    assert!(errors.is_empty(), "{:#?}", errors);
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, vec!["r", "e", "shared", "g"]);
    assert_eq!(entries[2].value, "from-env");
    assert_eq!(entries[2].scope, VariableScope::Environment);

    // 同一作用域重名 → 报错
    let mut dup = draft.clone();
    dup.http.variables.push(DraftVariable {
        id: "r3".to_string(),
        name: "r".to_string(),
        value: "2".to_string(),
        r#type: VariableType::String,
        enabled: true,
    });
    let (_entries, errors) = resolve_variables(&dup, &context);
    assert!(errors.iter().any(|error| error.code == "VARIABLE_DUPLICATE"));
    // 预览也会因此失败
    let preview = preview_draft(&dup, &{
        let mut context = context.clone();
        context.global.clear();
        context.environment.clear();
        context
    });
    assert!(!preview.ok);
}

#[test]
fn context_request_mirroring_draft_variables_is_not_a_duplicate() {
    // app 层会把草稿请求变量同时放进 context.request；两处同名是同一来源，不应报重名，
    // 且以草稿中的值为准。
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/users/{{token}}".to_string();
    draft.http.variables.push(DraftVariable {
        id: "v1".to_string(),
        name: "token".to_string(),
        value: "draft-value".to_string(),
        r#type: VariableType::String,
        enabled: true,
    });
    let context = VariableContext {
        global: vec![global("token", "global-value")],
        environment: vec![env_var("token", "env-value")],
        request: vec![VariableEntry {
            scope: VariableScope::Request,
            scope_id: None,
            name: "token".to_string(),
            value: "draft-value".to_string(),
            r#type: VariableType::String,
        }],
        environment_id: None,
        environment_name: None,
        snapshot: None,
    };
    let preview = preview_draft(&draft, &context);
    assert!(preview.ok, "mirrored request variables must not be duplicates: {:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(main.url, "http://127.0.0.1:18081/users/draft-value");
    assert_eq!(preview.variables.len(), 1);
    assert_eq!(preview.variables[0].scope, VariableScope::Request);

    // 同一个来源内真的重名仍然是错误
    let mut dup_context = context.clone();
    dup_context.request.push(dup_context.request[0].clone());
    let preview = preview_draft(&draft, &dup_context);
    assert!(preview.errors.iter().any(|error| error.code == "VARIABLE_DUPLICATE"));
}

#[test]
fn nested_variables_expand_and_escaped_braces_stay_literal() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/nest?q={{a}}".to_string();
    draft.http.headers.push(KeyValueRow::new("h1", "X-Lit", r"\{{token}}"));
    draft.http.headers.push(KeyValueRow::new("h2", "X-Real", "{{a}}"));
    let context = VariableContext::current(
        vec![
            global("a", "{{b}}"),
            global("b", "{{c}}"),
            global("c", "deep value"),
            global("token", "should-not-appear"),
        ],
        vec![],
        None,
        None,
    );
    let preview = preview_draft(&draft, &context);
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(main.url, "http://127.0.0.1:18081/nest?q=deep%20value");
    assert_eq!(header_value(&main.headers, "X-Lit"), Some("{{token}}"));
    assert_eq!(header_value(&main.headers, "X-Real"), Some("deep value"));
    let names: Vec<&str> = preview.variables.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, vec!["a", "b", "c"]);
    assert!(!names.contains(&"token"), "转义的字面量不算引用");
}

#[test]
fn missing_variable_reports_field_and_row_id() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/ok".to_string();
    let mut row = KeyValueRow::new("hdr-7", "X-Token", "Bearer {{nope}}");
    row.enabled = true;
    draft.http.headers.push(row);
    let preview = preview_draft(&draft, &empty_context());
    assert!(!preview.ok);
    let missing = preview
        .errors
        .iter()
        .find(|error| error.code == "VARIABLE_MISSING")
        .expect("missing variable error");
    assert_eq!(missing.field, "http.headers[0].value");
    assert_eq!(missing.row_id.as_deref(), Some("hdr-7"));
    assert!(missing.message.contains("nope"));

    // 缺失可同时定位多处
    draft.http.query.push(KeyValueRow::new("q-1", "q", "{{other}}"));
    let preview = preview_draft(&draft, &empty_context());
    assert!(preview
        .errors
        .iter()
        .any(|error| error.code == "VARIABLE_MISSING"
            && error.field == "http.query[0].value"
            && error.row_id.as_deref() == Some("q-1")));
}

#[test]
fn circular_and_too_deep_variable_references_are_located_errors() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/x?q={{a}}".to_string();
    let context = VariableContext::current(
        vec![global("a", "{{b}}"), global("b", "{{a}}")],
        vec![],
        None,
        None,
    );
    let preview = preview_draft(&draft, &context);
    assert!(!preview.ok);
    let cycle = preview
        .errors
        .iter()
        .find(|error| error.code == "VARIABLE_CYCLE")
        .expect("cycle error");
    assert_eq!(cycle.field, "http.url");
    assert!(cycle.message.contains("a"));
    assert!(cycle.message.contains("b"));

    // 自引用
    let self_cycle = VariableContext::current(vec![global("a", "x{{a}}")], vec![], None, None);
    let preview = preview_draft(&draft, &self_cycle);
    assert!(preview.errors.iter().any(|error| error.code == "VARIABLE_CYCLE"));

    // 超过 20 层
    let mut entries: Vec<VariableEntry> = Vec::new();
    for index in 0..25 {
        entries.push(global(
            &format!("v{index}"),
            &format!("{{{{v{}}}}}", index + 1),
        ));
    }
    entries.push(global("v25", "end"));
    let mut deep_draft = default_request_draft();
    deep_draft.http.url = "http://127.0.0.1:18081/x?q={{v0}}".to_string();
    let context = VariableContext::current(entries, vec![], None, None);
    let preview = preview_draft(&deep_draft, &context);
    assert!(!preview.ok);
    assert!(preview.errors.iter().any(|error| error.code == "VARIABLE_DEPTH"));
}

#[test]
fn encoding_is_applied_once_per_target_field() {
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "http://127.0.0.1:18081/users/{{path}}/end?q={{query}}&plus={{plus}}".to_string();
    draft.http.headers.push(KeyValueRow::new("h1", "X-Header", "{{header}}"));
    draft.http.cookies.push(KeyValueRow::new("c1", "sid", "{{cookie}}"));
    draft.http.body.kind = BodyKind::Raw;
    draft.http.body.text = "raw={{raw}}".to_string();
    let context = VariableContext::current(
        vec![
            global("path", "a/b c?d#e"),
            global("query", "中文 +/=?&"),
            global("plus", "a+b"),
            global("header", "a b 中文"),
            global("cookie", "a b;c=d"),
            global("raw", "a b&c=d"),
        ],
        vec![],
        None,
        None,
    );
    let main = preview_ok(&draft, &context);
    assert_eq!(
        main.url,
        "http://127.0.0.1:18081/users/a%2Fb%20c%3Fd%23e/end?q=%E4%B8%AD%E6%96%87%20%2B%2F%3D%3F%26&plus=a%2Bb"
    );
    assert_eq!(header_value(&main.headers, "X-Header"), Some("a b 中文"));
    assert_eq!(header_value(&main.headers, "Cookie"), Some("sid=a%20b%3Bc%3Dd"));
    assert_eq!(main.body.as_deref(), Some("raw=a b&c=d"));
}

#[test]
fn full_url_variable_at_start_is_inserted_unencoded() {
    let mut draft = default_request_draft();
    draft.http.url = "{{base}}/users/{{id}}?q={{q}}".to_string();
    let context = VariableContext::current(
        vec![
            global("base", "http://127.0.0.1:18081/api"),
            global("id", "a/b"),
            global("q", "x y"),
        ],
        vec![],
        None,
        None,
    );
    let main = preview_ok(&draft, &context);
    assert_eq!(main.url, "http://127.0.0.1:18081/api/users/a%2Fb?q=x%20y");
    assert!(main.template_curl.contains("'{{base}}/users/{{id}}?q={{q}}'"));
    // 模板再导入 + 同上下文 → 一致
    let parsed = parse_curl_to_draft(&main.template_curl);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    let reimported = preview_ok(&parsed.draft, &context);
    assert_eq!(reimported.url, main.url);

    // 完整 URL 变量（含自己的 query/fragment）
    let mut full = default_request_draft();
    full.http.url = "{{full}}".to_string();
    let context = VariableContext::current(
        vec![global("full", "https://example.test/p?x=1#frag")],
        vec![],
        None,
        None,
    );
    let main = preview_ok(&full, &context);
    assert_eq!(main.url, "https://example.test/p?x=1#frag");

    // 非开头的变量仍然编码
    let mut not_start = default_request_draft();
    not_start.http.url = "http://127.0.0.1:18081/{{seg}}".to_string();
    let context = VariableContext::current(
        vec![global("seg", "http://evil.test/x")],
        vec![],
        None,
        None,
    );
    let main = preview_ok(&not_start, &context);
    assert_eq!(main.url, "http://127.0.0.1:18081/http%3A%2F%2Fevil.test%2Fx");
}

#[test]
fn url_authority_variables_keep_ports_and_ipv6_but_path_values_still_encode() {
    // host 变量含端口：authority 里保留 `:`，不能按 encodeURIComponent 编成 %3A。
    let mut draft = default_request_draft();
    draft.http.url = "http://{{host}}/api/{{seg}}".to_string();
    let context = VariableContext::current(
        vec![
            global("host", "127.0.0.1:18081"),
            global("seg", "a/b:c d"),
        ],
        vec![],
        None,
        None,
    );
    let main = preview_ok(&draft, &context);
    assert_eq!(main.url, "http://127.0.0.1:18081/api/a%2Fb%3Ac%20d");
    // 模板再导入 + 同上下文 → authority 保持可用
    let parsed = parse_curl_to_draft(&main.template_curl);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(preview_ok(&parsed.draft, &context).url, main.url);

    // IPv6 字面量 + 变量主机位
    let mut v6 = default_request_draft();
    v6.http.url = "http://[{{host}}]/api".to_string();
    let context = VariableContext::current(vec![global("host", "::1")], vec![], None, None);
    let main = preview_ok(&v6, &context);
    assert_eq!(main.url, "http://[::1]/api");
    let parsed = parse_curl_to_draft(&main.template_curl);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(preview_ok(&parsed.draft, &context).url, main.url);

    // 主机变量仍不能注入路径、查询、userinfo 或端口：/ ? # @ 空白被编码，URL 校验拒绝。
    for bad in [
        "evil.test/path",
        "evil.test?x=1",
        "u@evil.test",
        "evil.test:80@victim",
        "evil.test#frag",
    ] {
        let mut injected = default_request_draft();
        injected.http.url = "http://{{host}}/api".to_string();
        let context = VariableContext::current(vec![global("host", bad)], vec![], None, None);
        let preview = preview_draft(&injected, &context);
        assert!(!preview.ok, "host variable {bad:?} must not inject URL structure");
        assert!(
            preview.errors.iter().any(|issue| issue.code == "INVALID_URL"),
            "host variable {bad:?} should fail URL validation: {:#?}",
            preview.errors
        );
    }
}

#[test]
fn header_newline_rejected_but_json_string_newline_escaped() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/x".to_string();
    draft.http.headers.push(KeyValueRow::new("h1", "X-Bad", "{{v}}"));
    let context = VariableContext::current(vec![global("v", "line1\nline2")], vec![], None, None);
    let preview = preview_draft(&draft, &context);
    assert!(!preview.ok);
    let issue = preview
        .errors
        .iter()
        .find(|error| error.code == "HEADER_NEWLINE")
        .expect("header newline error");
    assert_eq!(issue.field, "http.headers[0].value");
    assert_eq!(issue.row_id.as_deref(), Some("h1"));

    // 同样值进入 JSON 字符串：合法转义
    let mut json_draft = default_request_draft();
    json_draft.http.method = "POST".to_string();
    json_draft.http.url = "http://127.0.0.1:18081/x".to_string();
    json_draft.http.headers.push(KeyValueRow::new("h1", "Content-Type", "application/json"));
    json_draft.http.body.kind = BodyKind::Json;
    json_draft.http.body.text = r#"{"v": "{{v}}"}"#.to_string();
    let main = preview_ok(&json_draft, &context);
    let body: Json = serde_json::from_str(main.body.as_deref().unwrap()).expect("valid json");
    assert_eq!(body["v"], json!("line1\nline2"));
    assert!(!main.body.as_deref().unwrap().contains('\n'));

    // 直接写在 Header 值里的换行也必须拒绝
    let mut inline = default_request_draft();
    inline.http.url = "http://127.0.0.1:18081/x".to_string();
    inline.http.headers.push(KeyValueRow::new("h1", "X-Bad", "a\r\nb"));
    let preview = preview_draft(&inline, &empty_context());
    assert!(preview.errors.iter().any(|error| error.code == "HEADER_NEWLINE"));
}

#[test]
fn variable_type_validation_public_helper() {
    assert!(variable_value_valid("a", "anything \n 中文", "string").is_ok());
    assert!(variable_value_valid("a", "", "string").is_ok());
    assert!(variable_value_valid("a", "42", "number").is_ok());
    assert!(variable_value_valid("a", "-1.5", "number").is_ok());
    assert!(variable_value_valid("a", "1e3", "number").is_ok());
    assert!(variable_value_valid("a", "abc", "number").is_err());
    assert!(variable_value_valid("a", "", "number").is_err());
    assert!(variable_value_valid("a", "NaN", "number").is_err());
    assert!(variable_value_valid("a", "inf", "number").is_err());
    assert!(variable_value_valid("a", "true", "boolean").is_ok());
    assert!(variable_value_valid("a", "false", "boolean").is_ok());
    assert!(variable_value_valid("a", "yes", "boolean").is_err());
    assert!(variable_value_valid("a", "True", "boolean").is_err());
    assert!(variable_value_valid("a", r#"{"x":1}"#, "json").is_ok());
    assert!(variable_value_valid("a", "[1,2]", "json").is_ok());
    assert!(variable_value_valid("a", "\"text\"", "json").is_ok());
    assert!(variable_value_valid("a", "null", "json").is_ok());
    assert!(variable_value_valid("a", "{bad", "json").is_err());
    assert!(variable_value_valid("a", "x", "integer").is_err());
    assert!(variable_value_valid("  ", "x", "string").is_err());
}

#[test]
fn number_and_boolean_variables_inside_json_strings_are_text() {
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "http://127.0.0.1:18081/x".to_string();
    draft.http.headers.push(KeyValueRow::new("h1", "Content-Type", "application/json"));
    draft.http.body.kind = BodyKind::Json;
    draft.http.body.text = r#"{"n": "{{num}}", "b": "{{flag}}", "j": "{{obj}}"}"#.to_string();
    let context = VariableContext::current(
        vec![
            var(VariableScope::Global, "num", "42", VariableType::Number),
            var(VariableScope::Global, "flag", "true", VariableType::Boolean),
            var(VariableScope::Global, "obj", r#"{"a":1}"#, VariableType::Json),
        ],
        vec![],
        None,
        None,
    );
    let main = preview_ok(&draft, &context);
    let body: Json = serde_json::from_str(main.body.as_deref().unwrap()).expect("json");
    assert_eq!(body["n"], json!("42"));
    assert_eq!(body["b"], json!("true"));
    assert_eq!(body["j"], json!("{\"a\":1}"));
}

// ---------------------------------------------------------------------------
// 11. Options：解析、校验、导出再导入
// ---------------------------------------------------------------------------

#[test]
fn curl_options_parse_into_draft_and_match_old_parser() {
    let input = r#"curl -k -L --max-time 2.5 -x 'http://user:pass@127.0.0.1:8888' 'http://127.0.0.1:18081/x'"#;
    let draft = assert_matches_old(input);
    assert_eq!(draft.http.options.insecure, Some(true));
    assert_eq!(draft.http.options.follow_redirects, Some(true));
    assert_eq!(draft.http.options.timeout_ms, Some(2500));
    assert_eq!(draft.http.options.proxy, "http://127.0.0.1:8888/");
    assert_eq!(
        draft.http.options.proxy_authorization,
        basic_authorization("user:pass")
    );
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(main.options.insecure, Some(true));
    assert_eq!(main.options.redirect, Some(RedirectMode::Follow));
    assert_eq!(main.options.timeout_ms, Some(2500));
    assert_eq!(main.options.proxy.as_deref(), Some("http://127.0.0.1:8888/"));
    assert_eq!(
        main.options.proxy_authorization.as_deref(),
        Some(basic_authorization("user:pass").as_str())
    );
    assert!(main.actual_curl.contains("-k"));
    assert!(main.actual_curl.contains("-L"));
    assert!(main.actual_curl.contains("--max-time 2.5"));
    assert!(main.actual_curl.contains("--proxy-user 'user:pass'"));
    // 实际 cURL 再导入后选项/代理认证一致
    let re = reimport_actual(&main).main.expect("main");
    assert_eq!(re.options, main.options);
    // 模板 cURL 也保留选项
    let from_template = parse_curl_to_draft(&main.template_curl);
    assert!(from_template.errors.is_empty(), "{:#?}", from_template.errors);
    assert_eq!(preview_ok(&from_template.draft, &empty_context()).options, main.options);
}

#[test]
fn noproxy_and_timeout_fallbacks_and_explicit_false_options() {
    let direct = r#"curl --noproxy '*' -x 'http://127.0.0.1:8888' -U 'u:p' 'http://127.0.0.1:18081/x'"#;
    let draft = assert_matches_old(direct);
    assert_eq!(draft.http.options.proxy, "direct");
    assert_eq!(draft.http.options.proxy_authorization, "");
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(main.options.proxy.as_deref(), Some("direct"));
    assert_eq!(main.options.proxy_authorization, None);
    assert!(main.actual_curl.contains("--noproxy '*'"));
    let re = reimport_actual(&main).main.expect("main");
    assert_eq!(re.options, main.options);

    let timeout = r#"curl --connect-timeout 3 'http://127.0.0.1:18081/x'"#;
    let draft = assert_matches_old(timeout);
    assert_eq!(draft.http.options.timeout_ms, Some(3000));

    let both = r#"curl --connect-timeout 3 -m 2 'http://127.0.0.1:18081/x'"#;
    let draft = assert_matches_old(both);
    assert_eq!(draft.http.options.timeout_ms, Some(2000), "-m 优先于 --connect-timeout");

    let explicit_false = r#"curl --no-insecure --no-location 'http://127.0.0.1:18081/x'"#;
    let draft = assert_matches_old(explicit_false);
    assert_eq!(draft.http.options.insecure, Some(false));
    assert_eq!(draft.http.options.follow_redirects, Some(false));
    let main = preview_ok(&draft, &empty_context());
    assert_eq!(main.options.insecure, Some(false));
    assert_eq!(main.options.redirect, Some(RedirectMode::Manual));
    assert!(main.actual_curl.contains("--no-insecure"));
    assert!(main.actual_curl.contains("--no-location"));
    let re = reimport_actual(&main).main.expect("main");
    assert_eq!(re.options, main.options);

    let bare_proxy = r#"curl -x '127.0.0.1:8888' 'http://127.0.0.1:18081/x'"#;
    let draft = assert_matches_old(bare_proxy);
    assert_eq!(draft.http.options.proxy, "http://127.0.0.1:8888/");
}

#[test]
fn manual_options_validation_and_normalization() {
    let mut draft = default_request_draft();
    draft.http.url = "http://127.0.0.1:18081/x".to_string();
    draft.http.options.timeout_ms = Some(-1);
    draft.http.options.proxy = "ftp://127.0.0.1:21".to_string();
    draft.http.options.proxy_authorization = "Bearer x".to_string();
    let preview = preview_draft(&draft, &empty_context());
    assert!(!preview.ok);
    let codes: Vec<&str> = preview.errors.iter().map(|error| error.code.as_str()).collect();
    assert!(codes.contains(&"OPTIONS_TIMEOUT"), "{:#?}", preview.errors);
    assert!(codes.contains(&"INVALID_PROXY"), "{:#?}", preview.errors);
    for issue in &preview.errors {
        assert!(issue.field.starts_with("http.options."), "{issue:?}");
    }

    // 代理认证没有代理 → 报错
    let mut auth_only = default_request_draft();
    auth_only.http.url = "http://127.0.0.1:18081/x".to_string();
    auth_only.http.options.proxy_authorization = "Basic dTpw".to_string();
    let preview = preview_draft(&auth_only, &empty_context());
    assert!(preview.errors.iter().any(|error| error.code == "PROXY_AUTH_WITHOUT_PROXY"));

    // 手填代理：补协议、拆分凭据；非 Basic 认证在导出时给 warning
    let mut manual = default_request_draft();
    manual.http.url = "http://127.0.0.1:18081/x".to_string();
    manual.http.options.proxy = "127.0.0.1:8888".to_string();
    manual.http.options.proxy_authorization = "Bearer abc".to_string();
    manual.http.options.timeout_ms = Some(1500);
    let preview = preview_draft(&manual, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(main.options.proxy.as_deref(), Some("http://127.0.0.1:8888/"));
    assert_eq!(main.options.proxy_authorization.as_deref(), Some("Bearer abc"));
    assert!(
        preview
            .warnings
            .iter()
            .any(|warning| warning.code == "CURL_EXPORT_PROXY"),
        "non-Basic proxy auth must produce an export warning: {:#?}",
        preview.warnings
    );

    // 超时超过 24 小时：执行值保留，导出的 cURL 截断并有 warning
    let mut long_timeout = default_request_draft();
    long_timeout.http.url = "http://127.0.0.1:18081/x".to_string();
    long_timeout.http.options.timeout_ms = Some(90_000_000);
    let preview = preview_draft(&long_timeout, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(main.options.timeout_ms, Some(90_000_000));
    assert!(main.actual_curl.contains("--max-time 86400"));
    assert!(preview.warnings.iter().any(|warning| warning.code == "CURL_EXPORT_TIMEOUT"));
}

fn basic_authorization(credentials: &str) -> String {
    // 与 curl_parser 的 basic_auth 独立计算的期望值（user:pass 的 base64）。
    let encoded = match credentials {
        "user:pass" => "dXNlcjpwYXNz",
        "alice:s3cret" => "YWxpY2U6czNjcmV0",
        other => panic!("unexpected credentials {other}"),
    };
    format!("Basic {encoded}")
}

// ---------------------------------------------------------------------------
// 12. 导出再导入：引号/反斜杠/换行、禁用项、模板保留变量
// ---------------------------------------------------------------------------

#[test]
fn actual_and_template_curls_roundtrip_with_special_characters() {
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "http://127.0.0.1:18081/path/a%20b?q=x%20y&flag".to_string();
    draft.http.url = "http://127.0.0.1:18081/path/a%20b".to_string();
    draft.http.query.push(KeyValueRow {
        id: "q1".to_string(),
        name: "q".to_string(),
        value: "x y".to_string(),
        enabled: true,
        raw: Some("q=x%20y".to_string()),
        has_equals: Some(true),
        source: None,
    });
    draft.http.query.push(KeyValueRow {
        id: "q2".to_string(),
        name: "flag".to_string(),
        value: String::new(),
        enabled: true,
        raw: Some("flag".to_string()),
        has_equals: Some(false),
        source: None,
    });
    draft.http.headers.push(KeyValueRow::new(
        "h1",
        "X-Quote",
        "it's \"double\" \\ backslash $HOME `tick`",
    ));
    draft.http.headers.push(KeyValueRow::new("h2", "Content-Type", "application/json"));
    draft.http.body.kind = BodyKind::Json;
    draft.http.body.text = "{\"text\": \"line1\\nline2 it's \\\"quoted\\\" \\\\ tail\", \"n\": 1}".to_string();
    let main = preview_ok(&draft, &empty_context());

    // 导出文本必须正确引用，重新导入后语义一致
    let re = reimport_actual(&main).main.expect("main");
    semantic_compare(&main, &re, "actual special chars");
    let from_template = parse_curl_to_draft(&main.template_curl);
    assert!(from_template.errors.is_empty(), "{:#?}", from_template.errors);
    let template_main = preview_ok(&from_template.draft, &empty_context());
    semantic_compare(&main, &template_main, "template special chars");
    let re_body: Json = serde_json::from_str(re.body.as_deref().unwrap()).expect("json");
    assert_eq!(re_body["text"], json!("line1\nline2 it's \"quoted\" \\ tail"));
    assert_eq!(header_value(&re.headers, "X-Quote"), Some("it's \"double\" \\ backslash $HOME `tick`"));

    // 多行 raw 正文
    let mut raw = default_request_draft();
    raw.http.method = "POST".to_string();
    raw.http.url = "http://127.0.0.1:18081/raw".to_string();
    raw.http.body.kind = BodyKind::Raw;
    raw.http.body.text = "line1\nline2 with 'quotes' and \"double\" and \\ slash".to_string();
    raw.http.headers.push(KeyValueRow::new("h1", "Content-Type", "text/plain"));
    let main = preview_ok(&raw, &empty_context());
    let re = reimport_actual(&main).main.expect("main");
    assert_eq!(re.body, main.body);
    semantic_compare(&main, &re, "raw multiline");
    let from_template = parse_curl_to_draft(&main.template_curl);
    assert!(from_template.errors.is_empty(), "{:#?}", from_template.errors);
    assert_eq!(preview_ok(&from_template.draft, &empty_context()).body, main.body);
}

#[test]
fn template_curl_keeps_variables_while_actual_curl_has_resolved_values() {
    let mut draft = default_request_draft();
    draft.http.method = "POST".to_string();
    draft.http.url = "{{base}}/users/{{id}}".to_string();
    draft.http.query.push(KeyValueRow::new("q1", "q", "{{q}}"));
    draft.http.headers.push(KeyValueRow::new("h1", "Content-Type", "application/json"));
    draft.http.headers.push(KeyValueRow::new("h2", "X-Token", "{{token}}"));
    draft.http.cookies.push(KeyValueRow::new("c1", "sid", "{{sid}}"));
    draft.http.auth.kind = AuthKind::Bearer;
    draft.http.auth.token = "{{token}}".to_string();
    draft.http.body.kind = BodyKind::Json;
    draft.http.body.text = r#"{"name": "{{name}}", "n": {{num}}}"#.to_string();
    draft.http.variables.push(DraftVariable {
        id: "v1".to_string(),
        name: "local".to_string(),
        value: "req-local".to_string(),
        r#type: VariableType::String,
        enabled: true,
    });
    let context = VariableContext::current(
        vec![
            global("base", "http://127.0.0.1:18081/api"),
            global("id", "42"),
            global("q", "hello world"),
            global("token", "tok-value"),
            global("sid", "s 1"),
            global("name", "张 \"三\"\n"),
            var(VariableScope::Global, "num", "7", VariableType::Number),
        ],
        vec![],
        None,
        None,
    );
    let preview = preview_draft(&draft, &context);
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    // 模板保留占位符、不含解析后的明文
    assert!(main.template_curl.contains("{{base}}/users/{{id}}"));
    assert!(main.template_curl.contains("{{token}}"));
    assert!(main.template_curl.contains("{{sid}}"));
    assert!(main.template_curl.contains("{{name}}"));
    assert!(!main.template_curl.contains("tok-value"));
    assert!(!main.template_curl.contains("hello%20world"));
    // 实际 cURL 已展开变量
    assert!(main.actual_curl.contains("tok-value"));
    assert!(main.actual_curl.contains("hello%20world"));
    assert!(!main.actual_curl.contains("{{"));

    // 模板再导入 + 同上下文 → 等价
    let from_template = parse_curl_to_draft(&main.template_curl);
    assert!(from_template.errors.is_empty(), "{:#?}\n{}", from_template.errors, main.template_curl);
    let template_main = preview_ok(&from_template.draft, &context);
    semantic_compare(&main, &template_main, "template with variables");
    // 实际 cURL 再导入（空上下文，无变量）→ 等价
    let re = reimport_actual(&main).main.expect("main");
    semantic_compare(&main, &re, "actual with variables");

    // 模板 cURL 不应修改 rawCurl
    assert_eq!(draft.http.raw_curl, None);
    let mut imported = parse_ok(SAMPLE);
    let before = imported.http.raw_curl.clone();
    let _ = template_curl_of_http(&imported.http);
    let _ = preview_draft(&imported, &empty_context());
    assert_eq!(imported.http.raw_curl, before);
    imported.http.method = "PUT".to_string();
    let _ = preview_draft(&imported, &empty_context());
    assert_eq!(imported.http.raw_curl.as_deref(), Some(SAMPLE));
}

#[test]
fn json_template_roundtrip_keeps_types_with_non_json_or_disabled_content_type() {
    let context = VariableContext::current(
        vec![
            global("s", "hello"),
            var(VariableScope::Global, "n", "7", VariableType::Number),
        ],
        vec![],
        None,
        None,
    );
    let make_draft = |headers: Vec<KeyValueRow>| {
        let mut draft = default_request_draft();
        draft.http.method = "POST".to_string();
        draft.http.url = "http://127.0.0.1:18081/json".to_string();
        draft.http.headers = headers;
        draft.http.body.kind = BodyKind::Json;
        draft.http.body.text = r#"{"s": {{s}}, "n": {{n}}}"#.to_string();
        draft
    };

    // 显式非 JSON 的 Content-Type：模板含 {{占位符}} 不是合法 JSON，若导入端只看
    // Content-Type 会退化成 Raw，字符串变量不再加引号 → body 从 {"s": "hello"} 变 {"s": hello}。
    let draft = make_draft(vec![KeyValueRow::new("h1", "Content-Type", "text/plain")]);
    let main = preview_ok(&draft, &context);
    assert_eq!(main.body.as_deref(), Some(r#"{"s": "hello", "n": 7}"#));
    let parsed = parse_curl_to_draft(&main.template_curl);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(
        parsed.draft.http.body.kind,
        BodyKind::Json,
        "JSON-shaped template must stay Json even with text/plain Content-Type"
    );
    let reim = preview_ok(&parsed.draft, &context);
    assert_eq!(reim.body, main.body);
    assert_eq!(header_value(&reim.headers, "Content-Type"), Some("text/plain"));

    // 禁用 Content-Type 行：原预览抑制隐式 Content-Type，但正文仍是 JSON 类型；模板里
    // 没有可依赖的 Content-Type，导入端同样必须按 JSON 形模板判成 Json。
    let draft = make_draft(vec![KeyValueRow {
        id: "h1".to_string(),
        name: "Content-Type".to_string(),
        value: "application/json".to_string(),
        enabled: false,
        raw: None,
        has_equals: None,
        source: None,
    }]);
    let main = preview_ok(&draft, &context);
    assert_eq!(main.body.as_deref(), Some(r#"{"s": "hello", "n": 7}"#));
    assert!(header_value(&main.headers, "Content-Type").is_none());
    let parsed = parse_curl_to_draft(&main.template_curl);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(
        parsed.draft.http.body.kind,
        BodyKind::Json,
        "disabled-CT JSON template must stay Json"
    );
    let reim = preview_ok(&parsed.draft, &context);
    assert_eq!(reim.body, main.body);
    // 已知限制：禁用行不在模板中，再导入预览会为 JSON 正文补回隐式 application/json；
    // 这里按 lead 要求优先保证正文语义一致。

    // 无 Content-Type 的原有 JSON 模板路径仍然一致。
    let draft = make_draft(vec![]);
    let main = preview_ok(&draft, &context);
    let parsed = parse_curl_to_draft(&main.template_curl);
    assert!(parsed.errors.is_empty(), "{:#?}", parsed.errors);
    assert_eq!(preview_ok(&parsed.draft, &context).body, main.body);
}

#[test]
fn actual_curl_from_spec_matches_preview_and_roundtrips() {
    let spec = RequestSpec {
        url: "http://127.0.0.1:18081/x?a=1".to_string(),
        method: "PATCH".to_string(),
        headers: {
            let mut map = JsonMap::new();
            map.insert("X-A".to_string(), Json::String("a: b".to_string()));
            map.insert("Content-Type".to_string(), Json::String("application/json".to_string()));
            map
        },
        body: Some("{\"x\":\"it's\"}".to_string()),
        options: Some(RequestOptions {
            insecure: Some(true),
            redirect: Some(RedirectMode::Follow),
            timeout_ms: Some(1500),
            proxy: Some("http://user:pass@127.0.0.1:8888/".to_string()),
            proxy_authorization: None,
        }),
    };
    let curl = actual_curl_from_spec(&spec);
    let parsed = parse_curl_to_draft(&curl);
    assert!(parsed.errors.is_empty(), "{:#?}\n{curl}", parsed.errors);
    let main = preview_ok(&parsed.draft, &empty_context());
    assert_eq!(main.method, "PATCH");
    assert_eq!(main.url, "http://127.0.0.1:18081/x?a=1");
    assert_eq!(main.body, spec.body);
    assert_eq!(header_map(&main.headers), header_map(&[
        HeaderPair { name: "X-A".to_string(), value: "a: b".to_string() },
        HeaderPair { name: "Content-Type".to_string(), value: "application/json".to_string() },
    ]));
    assert_eq!(main.options.timeout_ms, Some(1500));
    assert_eq!(main.options.redirect, Some(RedirectMode::Follow));
    assert_eq!(main.options.insecure, Some(true));
    assert_eq!(main.options.proxy.as_deref(), Some("http://127.0.0.1:8888/"));
    assert_eq!(
        main.options.proxy_authorization.as_deref(),
        Some(basic_authorization("user:pass").as_str())
    );
}

// ---------------------------------------------------------------------------
// 13. 模型宽容反序列化 / 归一化 / resolved_to_spec / draft_to_task_fields
// ---------------------------------------------------------------------------

#[test]
fn normalize_draft_json_fills_defaults_and_ignores_unknown_fields() {
    let empty: RequestDraft = normalize_draft_json(&json!({})).expect("empty draft");
    assert_eq!(empty, default_request_draft());
    assert_eq!(empty.http.schema_version, 1);
    assert_eq!(empty.http.method, "GET");
    assert_eq!(empty.http.source, DraftSource::Manual);
    assert_eq!(empty.http.editor_mode, EditorMode::Params);
    assert_eq!(empty.http.auth.kind, AuthKind::None);
    assert_eq!(empty.http.body.kind, BodyKind::None);
    assert_eq!(empty.http.options, OptionsDraft::default());
    assert_eq!(empty.http.environment_id, None);
    assert!(!empty.precheck_enabled);
    assert!(!empty.notify_enabled);
    assert!(empty.precheck.is_none() && empty.notify.is_none());

    let partial = normalize_draft_json(&json!({
        "http": {
            "method": "post",
            "url": "http://127.0.0.1:18081/x",
            "query": [{"name": "a", "value": "1"}],
            "unknownField": true
        },
        "unknownTop": 1
    }))
    .expect("partial draft");
    assert_eq!(partial.http.method, "post");
    assert_eq!(partial.http.url, "http://127.0.0.1:18081/x");
    assert_eq!(partial.http.query.len(), 1);
    assert_eq!(partial.http.query[0].id, "");
    assert!(partial.http.query[0].enabled, "enabled 缺省为 true");
    assert_eq!(partial.http.query[0].has_equals, None);
    assert_eq!(partial.http.headers.len(), 0);
    // 预览时方法归一化为大写
    let main = preview_ok(&partial, &empty_context());
    assert_eq!(main.method, "POST");

    // 字符串形式也接受
    let from_string = normalize_draft_json(&Json::String(
        r#"{"http":{"url":"http://127.0.0.1:18081/s","body":{"kind":"raw","text":"a"}}}"#.to_string(),
    ))
    .expect("string draft");
    assert_eq!(from_string.http.body.kind, BodyKind::Raw);

    assert!(normalize_draft_json(&json!({"http": "nope"})).is_err());
    assert!(normalize_draft_json(&json!({"http": {"method": 12}})).is_err());

    // 默认草稿序列化 → 再归一化仍是同一份
    let roundtrip = normalize_draft_json(&serde_json::to_value(default_request_draft()).unwrap()).unwrap();
    assert_eq!(roundtrip, default_request_draft());
}

#[test]
fn serde_model_uses_camel_case_and_snapshot_context_accepts_aliases() {
    let draft = default_request_draft();
    let value = serde_json::to_value(&draft).unwrap();
    assert_eq!(value["schemaVersion"], json!(1));
    assert!(value.get("precheckEnabled").is_some());
    assert!(value.get("expectStatus").is_some());
    assert!(value["http"].get("rawCurl").is_some());
    assert_eq!(value["http"]["editorMode"], json!("params"));
    assert_eq!(value["http"]["environmentId"], Json::Null);
    assert_eq!(value["http"]["auth"]["customHeaderName"], json!(""));
    assert_eq!(value["http"]["options"]["followRedirects"], Json::Null);
    assert_eq!(value["http"]["options"]["insecure"], Json::Null);
    assert_eq!(value["conditions"]["requireAc"], json!(false));
    assert_eq!(value["conditions"]["dayType"], json!(""));

    let context: VariableContext = serde_json::from_value(json!({
        "global": [{"scope": "global", "scopeId": null, "name": "a", "value": "1", "type": "string"}],
        "environment": [],
        "environmentId": "env-1",
        "environmentName": "Env",
        "snapshot": null
    }))
    .unwrap();
    assert_eq!(context.environment_id.as_deref(), Some("env-1"));
    assert_eq!(context.global[0].r#type, VariableType::String);
    // snake_case 也被接受
    let snake: VariableContext = serde_json::from_value(json!({
        "global": [],
        "environment": [],
        "request": [],
        "environment_id": "env-2",
        "environment_name": "Env2",
        "snapshot": null
    }))
    .unwrap();
    assert_eq!(snake.environment_id.as_deref(), Some("env-2"));
}

#[test]
fn resolved_to_spec_and_draft_to_task_fields_helpers() {
    let mut draft = parse_ok(SAMPLE);
    draft.precheck_enabled = true;
    draft.notify_enabled = true;
    let mut pre = default_http_draft();
    pre.url = "http://127.0.0.1:18081/pre".to_string();
    pre.method = "GET".to_string();
    let mut notify = default_http_draft();
    notify.url = "http://127.0.0.1:18081/notify".to_string();
    notify.method = "POST".to_string();
    notify.body.kind = BodyKind::Raw;
    notify.body.text = "{\"ok\":true}".to_string();
    notify.headers.push(KeyValueRow::new("h1", "Content-Type", "application/json"));
    draft.precheck = Some(pre);
    draft.notify = Some(notify);
    draft.conditions.weekdays = vec![1, 2];
    draft.expect_status = "200".to_string();
    draft.expect_body = "ok".to_string();
    draft.expect_expr = "x".to_string();

    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    let fields = draft_to_task_fields(&draft, &empty_context()).expect("task fields");
    assert!(fields.precheck_enabled);
    assert!(fields.notify_enabled);
    assert_eq!(fields.conditions.weekdays, vec![1, 2]);
    assert_eq!(fields.expect_status, "200");
    assert_eq!(fields.expect_body, "ok");
    assert_eq!(fields.expect_expr, "x");
    let main = fields.main.clone();
    assert_eq!(fields.precheck.as_ref().map(|r| r.url.as_str()), Some("http://127.0.0.1:18081/pre"));
    assert_eq!(
        fields.notify.as_ref().map(|r| r.url.as_str()),
        Some("http://127.0.0.1:18081/notify")
    );
    assert_eq!(fields.notify.as_ref().and_then(|r| r.body.as_deref()), Some("{\"ok\":true}"));

    let spec = resolved_to_spec(&main);
    assert_eq!(spec.method, "POST");
    assert_eq!(spec.url, main.url);
    assert_eq!(spec.body, main.body);
    assert!(spec.headers.contains_key("Authorization"));
    assert_eq!(actual_curl_from_spec(&spec), main.actual_curl);
    assert_eq!(resolved_request_options(&main), RequestOptions::default());
    let parsed_back = reimport_actual(&main).main.expect("main");
    assert_eq!(resolved_to_spec(&parsed_back).headers, spec.headers);

    // 错误草稿 → Err(errors)
    let mut broken = draft.clone();
    broken.http.url = "not a url".to_string();
    let errors = draft_to_task_fields(&broken, &empty_context()).expect_err("should fail");
    assert!(errors.iter().any(|error| error.code == "INVALID_URL"));
}

// ---------------------------------------------------------------------------
// 14. 旧任务 → 草稿
// ---------------------------------------------------------------------------

fn base_task() -> TaskRow {
    TaskRow {
        id: "task-1".to_string(),
        name: "旧任务".to_string(),
        curl_command: None,
        request_url: String::new(),
        request_method: "GET".to_string(),
        request_headers: None,
        request_body: None,
        request_options: None,
        window_start: "09:00".to_string(),
        window_end: "18:00".to_string(),
        daily_jitter_minutes: 0,
        schedule_kind: "daily".to_string(),
        interval_seconds: None,
        interval_jitter_seconds: 0,
        interval_start_at: None,
        status: "active".to_string(),
        next_run_at: None,
        paused_from: None,
        paused_until: None,
        created_at: 0,
        updated_at: 0,
        sort_order: 0,
        notify_enabled: 0,
        notify_curl_command: None,
        notify_url: None,
        notify_method: None,
        notify_headers: None,
        notify_body: None,
        notify_options: None,
        precheck_enabled: 0,
        precheck_curl_command: None,
        precheck_url: None,
        precheck_method: None,
        precheck_headers: None,
        precheck_body: None,
        precheck_options: None,
        precheck_expect_status: None,
        precheck_expr: None,
        precheck_weekdays: None,
        precheck_time_start: None,
        precheck_time_end: None,
        precheck_require_ac: 0,
        precheck_ip_pattern: None,
        precheck_day_type: None,
        precheck_require_network: 0,
        log_retention_days: None,
        run_on_startup: 0,
        expect_status: None,
        expect_body: None,
        expect_expr: None,
        view_enabled: 0,
        view_template_id: None,
        view_template: None,
        view_card_fields: None,
    }
}

#[test]
fn legacy_task_with_curl_commands_maps_main_precheck_notify_and_conditions() {
    let mut task = base_task();
    task.curl_command = Some(SAMPLE.to_string());
    task.request_url = "http://ignored.example/should-not-win".to_string();
    task.request_method = "DELETE".to_string();
    task.request_headers = Some("{\"X-Ignored\":\"1\"}".to_string());
    task.request_body = Some("ignored".to_string());
    task.expect_status = Some(200);
    task.expect_body = Some("ok-body".to_string());
    task.expect_expr = Some("data.ok == true".to_string());
    task.precheck_enabled = 1;
    task.precheck_curl_command =
        Some("curl 'http://127.0.0.1:18081/pre' -H 'X-Pre: 1'".to_string());
    task.precheck_url = Some("http://ignored.example/pre".to_string());
    task.precheck_expect_status = Some(201);
    task.precheck_expr = Some("pre.ok".to_string());
    task.precheck_weekdays = Some("1,3,5".to_string());
    task.precheck_time_start = Some("08:30".to_string());
    task.precheck_time_end = Some("17:45".to_string());
    task.precheck_require_ac = 1;
    task.precheck_ip_pattern = Some("127.0.0.1".to_string());
    task.precheck_day_type = Some("workday".to_string());
    task.precheck_require_network = 1;
    task.notify_enabled = 1;
    task.notify_curl_command = Some(
        "curl 'http://127.0.0.1:18081/notify' -X POST -H 'Content-Type: application/json' --data-raw '{\"ok\":true}'"
            .to_string(),
    );
    task.notify_url = Some("http://ignored.example/notify".to_string());

    let draft = task_request_draft(&task);
    assert_eq!(draft.http.source, DraftSource::Task);
    assert_eq!(draft.http.raw_curl, task.curl_command);
    // 主请求以 cURL 为准（结构化字段不覆盖）
    assert_eq!(draft.http.method, "POST");
    assert_eq!(draft.http.url, "http://127.0.0.1:18081/users/42");
    assert_eq!(draft.http.query.len(), 4);
    assert_eq!(draft.http.body.kind, BodyKind::Json);

    assert!(draft.precheck_enabled);
    let pre = draft.precheck.as_ref().expect("precheck draft");
    assert_eq!(pre.raw_curl, task.precheck_curl_command);
    assert_eq!(pre.url, "http://127.0.0.1:18081/pre");
    assert_eq!(pre.source, DraftSource::Task);
    assert!(draft.notify_enabled);
    let notify = draft.notify.as_ref().expect("notify draft");
    assert_eq!(notify.raw_curl, task.notify_curl_command);
    assert_eq!(notify.method, "POST");
    assert_eq!(notify.url, "http://127.0.0.1:18081/notify");

    assert_eq!(draft.conditions.weekdays, vec![1, 3, 5]);
    assert_eq!(draft.conditions.time_start, "08:30");
    assert_eq!(draft.conditions.time_end, "17:45");
    assert!(draft.conditions.require_ac);
    assert!(draft.conditions.require_network);
    assert_eq!(draft.conditions.ip_pattern, "127.0.0.1");
    assert_eq!(draft.conditions.day_type, "workday");
    assert_eq!(draft.conditions.expect_status, "201");
    assert_eq!(draft.conditions.expr, "pre.ok");
    assert_eq!(draft.expect_status, "200");
    assert_eq!(draft.expect_body, "ok-body");
    assert_eq!(draft.expect_expr, "data.ok == true");

    // 无原始 cURL 缺失提示（三个请求都有 cURL）
    assert!(task_draft_warnings(&task).is_empty(), "{:#?}", task_draft_warnings(&task));

    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(
        main.url,
        "http://127.0.0.1:18081/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87"
    );
    assert_eq!(main.method, "POST");
    assert_eq!(
        header_value(&main.headers, "Cookie"),
        Some("sid=demo; lang=zh")
    );
    let pre_main = preview.precheck.expect("precheck");
    assert_eq!(header_value(&pre_main.headers, "X-Pre"), Some("1"));
    let notify_main = preview.notify.expect("notify");
    assert_eq!(notify_main.method, "POST");
    assert_eq!(notify_main.body.as_deref(), Some("{\"ok\":true}"));
    assert_eq!(header_value(&notify_main.headers, "Content-Type"), Some("application/json"));
}

#[test]
fn legacy_task_curl_branch_uses_stored_options_not_curl_flags() {
    // 旧任务正式执行只读 *_options 列；curl 文本里的 -k/-L/--max-time/-x 不参与定时执行。
    // 转草稿（打开到接口调试/快捷试跑）必须用落库 options 覆盖 curl 解析出的选项。
    let mut task = base_task();
    task.curl_command = Some(
        "curl -k -L --max-time 10 -x 'http://127.0.0.1:8888' -U 'u:p' 'http://127.0.0.1:18081/users/42'"
            .to_string(),
    );
    task.request_options = Some(
        r#"{"timeoutMs":1500,"proxy":"http://127.0.0.1:8889","proxyAuthorization":"Basic dTpw","insecure":false,"redirect":"manual"}"#
            .to_string(),
    );
    task.precheck_enabled = 1;
    task.precheck_curl_command =
        Some("curl -k --max-time 5 'http://127.0.0.1:18081/pre'".to_string());
    task.precheck_options = Some(r#"{"insecure":false,"timeoutMs":2000}"#.to_string());
    task.notify_enabled = 1;
    task.notify_curl_command = Some("curl -k -L 'http://127.0.0.1:18081/notify'".to_string());
    task.notify_options =
        Some(r#"{"insecure":true,"redirect":"follow","timeoutMs":3000}"#.to_string());

    let draft = task_request_draft(&task);
    assert_eq!(draft.http.options.timeout_ms, Some(1500), "curl --max-time 10 must not win");
    assert_eq!(draft.http.options.insecure, Some(false), "curl -k must not win");
    assert_eq!(draft.http.options.follow_redirects, Some(false), "curl -L must not win");
    assert_eq!(draft.http.options.proxy, "http://127.0.0.1:8889");
    assert_eq!(draft.http.options.proxy_authorization, "Basic dTpw");
    let pre = draft.precheck.as_ref().expect("precheck draft");
    assert_eq!(pre.options.timeout_ms, Some(2000));
    assert_eq!(pre.options.insecure, Some(false));
    assert_eq!(pre.options.follow_redirects, None);
    let notify = draft.notify.as_ref().expect("notify draft");
    assert_eq!(notify.options.timeout_ms, Some(3000));
    assert_eq!(notify.options.insecure, Some(true));
    assert_eq!(notify.options.follow_redirects, Some(true));

    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(main.options.timeout_ms, Some(1500));
    assert_eq!(main.options.insecure, Some(false));
    assert_eq!(main.options.redirect, Some(RedirectMode::Manual));
    assert_eq!(main.options.proxy.as_deref(), Some("http://127.0.0.1:8889/"));
    assert_eq!(main.options.proxy_authorization.as_deref(), Some("Basic dTpw"));
    let pre_main = preview.precheck.expect("precheck");
    assert_eq!(pre_main.options.timeout_ms, Some(2000));
    assert_eq!(pre_main.options.insecure, Some(false));
    let notify_main = preview.notify.expect("notify");
    assert_eq!(notify_main.options.timeout_ms, Some(3000));
    assert_eq!(notify_main.options.insecure, Some(true));
    assert_eq!(notify_main.options.redirect, Some(RedirectMode::Follow));

    // "{}" 与缺失列都按默认（继承全局）处理，与 executor::parse_request_options 一致；
    // curl 文本里的 -k/-L/--max-time 不会泄漏成执行选项。
    let mut defaults = base_task();
    defaults.curl_command =
        Some("curl -k -L --max-time 10 'http://127.0.0.1:18081/x'".to_string());
    defaults.request_options = Some("{}".to_string());
    let draft = task_request_draft(&defaults);
    assert_eq!(draft.http.options, OptionsDraft::default());
    defaults.request_options = None;
    let draft = task_request_draft(&defaults);
    assert_eq!(draft.http.options, OptionsDraft::default());
}

#[test]
fn legacy_structured_task_restores_without_fabricating_raw_curl() {
    let mut task = base_task();
    task.request_url =
        "http://127.0.0.1:18081/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87".to_string();
    task.request_method = "POST".to_string();
    task.request_headers = Some(
        r#"{"Content-Type":"application/json","Authorization":"Bearer demo-token","X-Trace":"a:b"}"#
            .to_string(),
    );
    task.request_body = Some(r#"{"userId":42,"profile":{"name":"张三","enabled":true},"ids":[1,2]}"#.to_string());
    task.request_options = Some(
        r#"{"timeoutMs":1500,"proxy":"http://127.0.0.1:8888","proxyAuthorization":"Basic dTpw","insecure":true,"redirect":"follow"}"#
            .to_string(),
    );
    task.expect_status = Some(204);

    let draft = task_request_draft(&task);
    assert_eq!(draft.http.source, DraftSource::Task);
    assert_eq!(draft.http.raw_curl, None, "不能伪造原始 cURL");
    assert_eq!(draft.http.url, "http://127.0.0.1:18081/users/42");
    assert_eq!(draft.http.method, "POST");
    let names: Vec<&str> = draft.http.headers.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, vec!["Content-Type", "Authorization", "X-Trace"]);
    let query: Vec<(&str, &str)> = draft
        .http
        .query
        .iter()
        .map(|row| (row.name.as_str(), row.value.as_str()))
        .collect();
    assert_eq!(
        query,
        vec![("tag", "a"), ("tag", "b"), ("empty", ""), ("q", "中文")]
    );
    assert_eq!(draft.http.body.kind, BodyKind::Json);
    assert_eq!(draft.expect_status, "204");

    let warnings = task_draft_warnings(&task);
    assert!(warnings.iter().any(|w| w.code == "LEGACY_NO_RAW_CURL"));
    assert!(warnings.iter().any(|w| w.path_is("http.rawCurl")));

    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(
        main.url,
        "http://127.0.0.1:18081/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87"
    );
    assert_eq!(
        main.headers,
        vec![
            HeaderPair { name: "Content-Type".to_string(), value: "application/json".to_string() },
            HeaderPair { name: "Authorization".to_string(), value: "Bearer demo-token".to_string() },
            HeaderPair { name: "X-Trace".to_string(), value: "a:b".to_string() },
        ],
        "旧结构化任务不额外补 Accept/Content-Type"
    );
    assert_eq!(
        main.body.as_deref(),
        Some(r#"{"userId":42,"profile":{"name":"张三","enabled":true},"ids":[1,2]}"#)
    );
    assert_eq!(main.options.timeout_ms, Some(1500));
    assert_eq!(main.options.proxy.as_deref(), Some("http://127.0.0.1:8888/"));
    assert_eq!(main.options.proxy_authorization.as_deref(), Some("Basic dTpw"));
    assert_eq!(main.options.insecure, Some(true));
    assert_eq!(main.options.redirect, Some(RedirectMode::Follow));

    // 对照旧结构化 normalize_structured：方法/URL/头/正文一致
    let old = normalize_structured(&StructuredRequestInput {
        url: task.request_url.clone(),
        method: Some(task.request_method.clone()),
        headers: Some(
            serde_json::from_str::<JsonMap>(task.request_headers.as_deref().unwrap()).unwrap(),
        ),
        header_lines: None,
        body: task.request_body.clone(),
    })
    .expect("old structured");
    assert_eq!(main.method, old.method);
    assert_eq!(main.url, encode_url_for_request(&old.url));
    assert_eq!(main.body, old.body);
    let old_headers: HashMap<String, String> = old
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), value.as_str().unwrap_or("").to_string()))
        .collect();
    assert_eq!(header_map(&main.headers), old_headers);
}

#[test]
fn legacy_structured_empty_body_is_raw_empty_not_none() {
    let mut task = base_task();
    task.request_url = "http://127.0.0.1:18081/empty-body".to_string();
    task.request_method = "POST".to_string();
    task.request_body = Some(String::new());
    task.request_headers = Some("{}".to_string());
    let draft = task_request_draft(&task);
    assert_eq!(draft.http.body.kind, BodyKind::Raw);
    assert_eq!(draft.http.body.text, "");
    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert_eq!(main.body.as_deref(), Some(""), "空字符串正文保留");
    assert!(
        header_value(&main.headers, "Content-Type").is_none(),
        "旧结构化请求不应被隐式补 Content-Type"
    );
    // 再导出实际 cURL 会提示不可无损（无 Content-Type 且带正文）；执行用的 resolved 仍正确
    assert!(preview.warnings.iter().any(|w| w.code == "CURL_EXPORT_LOSS"));

    // 没有正文时 kind none / body none
    let mut none = task.clone();
    none.request_body = None;
    let draft = task_request_draft(&none);
    assert_eq!(draft.http.body.kind, BodyKind::None);
    assert_eq!(preview_ok(&draft, &empty_context()).body, None);
}

#[test]
fn legacy_task_double_braces_stay_literal_and_are_not_variables() {
    // 结构化任务 + 字面双花括号
    let mut task = base_task();
    task.request_url = "http://127.0.0.1:18081/p?x={{keep}}".to_string();
    task.request_method = "POST".to_string();
    task.request_headers =
        Some(r#"{"Content-Type":"application/json","X-Keep":"{{keep}}"}"#.to_string());
    task.request_body = Some(r#"{"v":"{{keep}}"}"#.to_string());
    let draft = task_request_draft(&task);
    assert!(draft.http.raw_curl.is_none());
    let preview = preview_draft(&draft, &empty_context());
    assert!(
        preview.ok,
        "旧任务的双花括号不得被当成变量：{:#?}",
        preview.errors
    );
    let main = preview.main.expect("main");
    assert!(main.url.contains("%7B%7Bkeep%7D%7D"), "url: {}", main.url);
    assert_eq!(header_value(&main.headers, "X-Keep"), Some("{{keep}}"));
    assert_eq!(main.body.as_deref(), Some(r#"{"v":"{{keep}}"}"#));

    // cURL 形式旧任务里的双花括号同样保持字面量
    let mut curl_task = base_task();
    curl_task.curl_command = Some(
        "curl 'http://127.0.0.1:18081/p?x={{keep}}' -H 'X-Keep: {{keep}}' -d '{{keep}}'"
            .to_string(),
    );
    let draft = task_request_draft(&curl_task);
    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    let main = preview.main.expect("main");
    assert!(main.url.contains("%7B%7Bkeep%7D%7D"), "url: {}", main.url);
    assert_eq!(header_value(&main.headers, "X-Keep"), Some("{{keep}}"));
    assert_eq!(main.body.as_deref(), Some("{{keep}}"));
    // 与旧解析器（未转义）执行值一致（URL 经执行前编码）
    let old = parse_curl_command(curl_task.curl_command.as_deref().unwrap()).expect("old curl");
    assert_eq!(main.url, encode_url_for_request(&old.url));
    assert_eq!(main.body, old.body);
    assert_eq!(header_value(&main.headers, "X-Keep"), Some("{{keep}}"));
}

#[test]
fn legacy_task_structured_precheck_and_notify_and_missing_notify() {
    let mut task = base_task();
    task.request_url = "http://127.0.0.1:18081/main".to_string();
    task.request_headers = Some("{}".to_string());
    task.precheck_enabled = 1;
    task.precheck_url = Some("http://127.0.0.1:18081/pre".to_string());
    task.precheck_method = Some("GET".to_string());
    task.precheck_headers = Some(r#"{"X-Pre":"1"}"#.to_string());
    task.precheck_body = None;
    task.precheck_expect_status = Some(200);
    task.precheck_weekdays = Some("[2,4,6]".to_string());
    task.notify_enabled = 1;
    task.notify_url = Some("http://127.0.0.1:18081/notify".to_string());
    task.notify_method = Some("POST".to_string());
    task.notify_headers = Some(r#"{"Content-Type":"text/plain"}"#.to_string());
    task.notify_body = Some("hello".to_string());

    let draft = task_request_draft(&task);
    assert_eq!(draft.http.raw_curl, None);
    let pre = draft.precheck.as_ref().expect("structured precheck");
    assert_eq!(pre.raw_curl, None);
    assert_eq!(pre.url, "http://127.0.0.1:18081/pre");
    let notify = draft.notify.as_ref().expect("structured notify");
    assert_eq!(notify.raw_curl, None);
    assert_eq!(notify.url, "http://127.0.0.1:18081/notify");
    assert_eq!(notify.method, "POST");
    assert_eq!(notify.body.text, "hello");
    assert_eq!(draft.conditions.weekdays, vec![2, 4, 6]);
    assert_eq!(draft.conditions.expect_status, "200");
    let warnings = task_draft_warnings(&task);
    assert!(warnings.iter().any(|w| w.path_is("precheck.rawCurl") && w.code == "LEGACY_NO_RAW_CURL"));
    assert!(warnings.iter().any(|w| w.path_is("notify.rawCurl") && w.code == "LEGACY_NO_RAW_CURL"));
    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    assert!(preview.precheck.is_some());
    let notify_main = preview.notify.expect("notify");
    assert_eq!(notify_main.body.as_deref(), Some("hello"));
    assert_eq!(header_value(&notify_main.headers, "Content-Type"), Some("text/plain"));

    // 启用通知但没有通知请求 → warning + 预览 NOTIFY_REQUIRED
    let mut missing = base_task();
    missing.request_url = "http://127.0.0.1:18081/main".to_string();
    missing.request_headers = Some("{}".to_string());
    missing.notify_enabled = 1;
    let draft = task_request_draft(&missing);
    assert!(draft.notify.is_none());
    let warnings = task_draft_warnings(&missing);
    assert!(warnings.iter().any(|w| w.code == "LEGACY_NOTIFY_MISSING"));
    let preview = preview_draft(&draft, &empty_context());
    assert!(!preview.ok);
    assert!(preview.errors.iter().any(|error| error.code == "NOTIFY_REQUIRED"));
}

#[test]
fn legacy_task_precheck_enabled_with_only_local_conditions_has_no_precheck_request() {
    let mut task = base_task();
    task.request_url = "http://127.0.0.1:18081/main".to_string();
    task.request_headers = Some("{}".to_string());
    task.precheck_enabled = 1;
    task.precheck_weekdays = Some("0,6".to_string());
    task.precheck_time_start = Some("10:00".to_string());
    task.precheck_time_end = Some("12:00".to_string());
    task.precheck_require_ac = 1;
    task.precheck_day_type = Some("offday".to_string());
    task.precheck_require_network = 1;
    let draft = task_request_draft(&task);
    assert!(draft.precheck_enabled);
    assert!(draft.precheck.is_none());
    assert_eq!(draft.conditions.weekdays, vec![0, 6]);
    assert_eq!(draft.conditions.day_type, "offday");
    assert!(draft.conditions.require_ac && draft.conditions.require_network);
    let preview = preview_draft(&draft, &empty_context());
    assert!(preview.ok, "{:#?}", preview.errors);
    assert!(preview.precheck.is_none());
    let warnings = task_draft_warnings(&task);
    assert!(
        !warnings.iter().any(|w| w.code == "LEGACY_NO_RAW_CURL" && w.field.starts_with("precheck")),
        "没有前置请求时不应提示缺少前置 cURL：{:#?}",
        warnings
    );
}

#[test]
fn legacy_task_with_invalid_curl_reports_warning_and_still_returns_draft() {
    let mut task = base_task();
    task.curl_command = Some("curl 'http://127.0.0.1:18081/broken' -F 'file=@x.bin'".to_string());
    task.request_url = "http://127.0.0.1:18081/fallback".to_string();
    let draft = task_request_draft(&task);
    // 仍以 cURL 为准（旧执行路径也优先 cURL）；原文保留
    assert_eq!(draft.http.raw_curl, task.curl_command);
    assert_eq!(draft.http.url, "http://127.0.0.1:18081/broken");
    let warnings = task_draft_warnings(&task);
    assert!(
        warnings
            .iter()
            .any(|w| w.code == "CURL_UNSUPPORTED_PARAM" || w.code == "LEGACY_CURL_INVALID"),
        "{:#?}",
        warnings
    );
    // 直接重新导入原文一定报错（不允许静默丢参数）；打开的草稿本身只含可识别字段，
    // 调用方必须展示 task_draft_warnings 并避免把该草稿当成原任务的无损等价物。
    let raw_errors = parse_curl_to_draft(task.curl_command.as_deref().unwrap()).errors;
    assert!(!raw_errors.is_empty());
    let _ = preview_draft(&draft, &empty_context());
}

trait IssuePathExt {
    fn path_is(&self, path: &str) -> bool;
}

impl IssuePathExt for FieldIssue {
    fn path_is(&self, path: &str) -> bool {
        self.field == path
    }
}
