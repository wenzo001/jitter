//! 数据展示模板的核心行为：真实 `/v1/quota` 响应当夹具，逐字断言。

use jitter_core::view::{
    infer_template, lookup, numeric_at, parse_path, parse_template, resolve, resolve_card,
    RenderOpts, Sample, ViewTemplate,
};

/// 额度模板（测试夹具）：与交付给用户的模板一致，含副行与百分比拆分。
const QUOTA_TEMPLATE: &str = r#"{
  "version": 1,
  "name": "璇玑额度",
  "models": ["deepseek-flash", "deepseek-v4-pro"],
  "card": {
    "items": [
      { "label": "flash", "path": "$.models[model=deepseek-flash].windows.5h", "format": "used_of_limit" },
      { "label": "pro", "path": "$.models[model=deepseek-v4-pro].windows.5h", "format": "used_of_limit" }
    ]
  },
  "blocks": [
    { "type": "status", "label": "当前窗口", "path": "$.current_window", "format": "window" },
    {
      "type": "table",
      "title": "额度",
      "path": "$.models",
      "maxRows": 10,
      "columns": [
        { "label": "模型", "path": "model" },
        { "label": "5 小时", "path": "windows.5h", "format": "used_of_limit", "compare": "prev_success",
          "tones": [{ "gte": 80, "tone": "warn" }, { "gte": 100, "tone": "danger" }],
          "subPath": "windows.5h.reset_at", "subFormat": "datetime", "subPrefix": "重置 " },
        { "label": "本周", "path": "windows.week", "format": "used_of_limit",
          "tones": [{ "gte": 80, "tone": "warn" }, { "gte": 100, "tone": "danger" }],
          "subPath": "windows.week.reset_at", "subFormat": "datetime", "subPrefix": "重置 " },
        { "label": "本月", "path": "windows.month", "format": "used_of_limit",
          "tones": [{ "gte": 80, "tone": "warn" }, { "gte": 100, "tone": "danger" }],
          "subPath": "windows.month.reset_at", "subFormat": "datetime", "subPrefix": "重置 " }
      ]
    },
    { "type": "trend", "title": "flash 的 5h 用量", "format": "token", "limit": 10,
      "path": "$.models[model=deepseek-flash].windows.5h.used" }
  ]
}"#;

/// 公司网关 `GET /v1/quota` 的真实返回（2026-12-07 16:19:55 北京时间）。
const QUOTA_BODY: &str = r#"{
  "api_key": "伏dd",
  "timezone": "Asia/Shanghai",
  "now": "2026-12-07T16:19:55+08:00",
  "current_window": {
    "name": "B",
    "start": "2026-12-07T07:30:00Z",
    "end": "19:30",
    "reset_at": "2026-12-08T02:30:00Z"
  },
  "models": [
    {
      "model": "deepseek-flash",
      "source": "group:deepseek-flash",
      "windows": {
        "5h": { "used": 3623988, "limit": 200000000, "reset_at": "2026-12-08T02:30:00Z", "active": true },
        "month": { "used": 5254912, "limit": 5000000000, "reset_at": "2027-01-01T00:00:00Z", "active": true },
        "week": { "used": 5254912, "limit": 1000000000, "reset_at": "2026-12-14T00:00:00Z", "active": true }
      }
    },
    {
      "model": "deepseek-v4-pro",
      "source": "group:deepseek-v4-pro",
      "windows": {
        "5h": { "used": 0, "limit": 50000000, "reset_at": "2026-12-08T02:30:00Z", "active": true },
        "month": { "used": 0, "limit": 1000000000, "reset_at": "2027-01-01T00:00:00Z", "active": true },
        "week": { "used": 0, "limit": 250000000, "reset_at": "2026-12-14T00:00:00Z", "active": true }
      }
    },
    {
      "model": "glm-5.3-flash",
      "source": "group:glm-5.3-flash",
      "windows": {
        "5h": { "used": 0, "limit": 200000000, "reset_at": "2026-12-08T02:30:00Z", "active": true },
        "month": { "used": 0, "limit": 5000000000, "reset_at": "2027-01-01T00:00:00Z", "active": true },
        "week": { "used": 0, "limit": 1000000000, "reset_at": "2026-12-14T00:00:00Z", "active": true }
      }
    }
  ]
}"#;

fn now_ms() -> i64 {
    chrono::DateTime::parse_from_rfc3339("2026-12-07T16:19:55+08:00")
        .expect("now")
        .timestamp_millis()
}

fn opts() -> RenderOpts {
    RenderOpts {
        offset_minutes: 8 * 60,
        now_ms: now_ms(),
        body_limit_bytes: 100 * 1024,
        stale: false,
    }
}

fn sample(body: &str) -> Sample {
    Sample {
        log_id: 1,
        executed_at: now_ms(),
        status: Some(200),
        duration_ms: Some(128),
        body: Some(body.to_string()),
    }
}

fn quota_template() -> ViewTemplate {
    parse_template(QUOTA_TEMPLATE).expect("额度模板必须能解析").0
}

/// 取表格块里某一格的文本（`body` 是块的 body，不是整块）。
fn cell(body: &serde_json::Value, row: usize, column: usize) -> String {
    body["rows"][row][column]["text"]
        .as_str()
        .unwrap_or("<missing>")
        .to_string()
}

fn percent_cell(body: &serde_json::Value, row: usize, column: usize) -> String {
    body["rows"][row][column]["percentText"]
        .as_str()
        .unwrap_or("<missing>")
        .to_string()
}

fn sub_cell(body: &serde_json::Value, row: usize, column: usize) -> String {
    body["rows"][row][column]["sub"]
        .as_str()
        .unwrap_or("<missing>")
        .to_string()
}

#[test]
fn builtin_templates_are_generic_and_parse() {
    let builtins = jitter_core::view::builtin_templates();
    assert_eq!(builtins.len(), 3, "只内置通用模板（自动推断 / 键值 / 表格）");
    for (id, _, raw) in &builtins {
        parse_template(raw)
            .unwrap_or_else(|issues| panic!("内置模板 {id} 解析失败: {issues:?}"));
        assert!(
            !raw.contains("models"),
            "内置模板不该绑定具体接口或模型：{id}"
        );
    }
}

#[test]
fn quota_template_is_not_builtin() {
    assert!(
        jitter_core::view::builtin_templates()
            .iter()
            .all(|(id, _, _)| *id != "builtin_quota"),
        "璇玑额度模板由用户自己添加，不内置"
    );
}

#[test]
fn quota_card_shows_percentage_for_pinned_models() {
    let template = quota_template();
    let view = resolve(
        &template,
        Some(&sample(QUOTA_BODY)),
        None,
        &[],
        &opts(),
    );
    let labels: Vec<&str> = view.card.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(labels, vec!["flash", "pro"]);
    // 3623988 / 200000000 = 1.811994%
    assert_eq!(view.card[0].text, "1.81%");
    assert_eq!(view.card[1].text, "0.00%");
    assert_eq!(view.card[0].percent, Some(view.card[0].percent.unwrap()));
    assert!(!view.stale);
}

#[test]
fn quota_table_renders_used_limit_percent_and_reset_time() {
    let template = quota_template();
    let view = resolve(&template, Some(&sample(QUOTA_BODY)), None, &[], &opts());
    let table = view
        .blocks
        .iter()
        .find(|block| block.kind == "table")
        .expect("必须有表格块");

    let columns: Vec<&str> = table.body["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .filter_map(|value| value.as_str())
        .collect();
    assert_eq!(columns, vec!["模型", "5 小时", "本周", "本月"]);

    // 模板里 models 只声明了 flash + pro，所以只有两行。
    assert_eq!(table.body["rows"].as_array().map(Vec::len), Some(2));
    assert_eq!(cell(&table.body, 0, 0), "deepseek-flash");
    assert_eq!(cell(&table.body, 0, 1), "3.62M / 200M");
    assert_eq!(percent_cell(&table.body, 0, 1), "1.81%");
    // 每个窗口列下面挂自己的重置时间（不再单独占一列）。
    // 2026-12-08T02:30:00Z → 北京时间 12-08 10:30，相对"今天"是"明天"。
    assert_eq!(sub_cell(&table.body, 0, 1), "重置 明天 10:30");
    assert_eq!(cell(&table.body, 0, 2), "5.25M / 1B");
    assert_eq!(percent_cell(&table.body, 0, 2), "0.53%");
    assert_eq!(sub_cell(&table.body, 0, 2), "重置 12-14 08:00");
    assert_eq!(cell(&table.body, 0, 3), "5.25M / 5B");
    assert_eq!(percent_cell(&table.body, 0, 3), "0.11%");
    assert_eq!(sub_cell(&table.body, 0, 3), "重置 2027-01-01 08:00");
    assert_eq!(cell(&table.body, 1, 1), "0 / 50M");
    assert_eq!(percent_cell(&table.body, 1, 1), "0.00%");
}

#[test]
fn quota_status_block_keeps_local_end_string_and_converts_start() {
    let template = quota_template();
    let view = resolve(&template, Some(&sample(QUOTA_BODY)), None, &[], &opts());
    let status = view
        .blocks
        .iter()
        .find(|block| block.kind == "status")
        .expect("必须有状态块");
    // start 07:30Z → 15:30（转时区）；end 是接口给的本地串，原样保留。
    assert_eq!(status.body["item"]["text"], "B 15:30–19:30");
    assert_eq!(
        status.body["item"]["full"],
        "B 15:30–19:30 · 明天 10:30 重新计数"
    );
}

#[test]
fn models_filter_falls_back_to_all_rows_when_names_disappear() {
    let raw = r#"{"version":1,"models":["不存在的模型"],"blocks":[{"type":"table","path":"$.models","columns":[{"label":"模型","path":"model"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(QUOTA_BODY)), None, &[], &opts());
    let table = &view.blocks[0];
    assert_eq!(table.body["rows"].as_array().map(Vec::len), Some(3));

}

#[test]
fn zero_limit_renders_as_unlimited() {
    let body = r#"{"models":[{"model":"m","windows":{"5h":{"used":123,"limit":0}}}]}"#;
    let raw = r#"{"version":1,"blocks":[{"type":"table","path":"$.models","columns":[
        {"label":"5h","path":"windows.5h","format":"used_of_limit"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(body)), None, &[], &opts());
    assert_eq!(cell(&view.blocks[0].body, 0, 0), "123 / 不限");
}

#[test]
fn window_outside_period_renders_placeholder() {
    let body = r#"{"current_window":null,"models":[]}"#;
    let raw = r#"{"version":1,"blocks":[{"type":"status","path":"$.current_window","format":"window"}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(body)), None, &[], &opts());
    assert_eq!(view.blocks[0].body["item"]["text"], "窗口外，不计数");
}

#[test]
fn compare_adds_arrow_against_previous_sample() {
    let previous_body = r#"{"models":[{"model":"m","windows":{"5h":{"used":100,"limit":10000}}}]}"#;
    let current_body = r#"{"models":[{"model":"m","windows":{"5h":{"used":150,"limit":10000}}}]}"#;
    let raw = r#"{"version":1,"blocks":[{"type":"table","path":"$.models","columns":[
        {"label":"5h","path":"windows.5h","format":"used_of_limit","compare":"prev_success"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(current_body)),
        Some(&sample(previous_body)),
        &[],
        &opts(),
    );
    // 1.00% → 1.50%，+50.00%；箭头挂在百分比上，数值行保持干净。
    assert_eq!(cell(&view.blocks[0].body, 0, 0), "150 / 10K");
    assert_eq!(percent_cell(&view.blocks[0].body, 0, 0), "1.50% ▲ +50.00%");
}

#[test]
fn compare_shows_new_instead_of_infinity_when_previous_is_zero() {
    let previous_body = r#"{"models":[{"model":"m","windows":{"5h":{"used":0,"limit":10000}}}]}"#;
    let current_body = r#"{"models":[{"model":"m","windows":{"5h":{"used":50,"limit":10000}}}]}"#;
    let raw = r#"{"version":1,"blocks":[{"type":"table","path":"$.models","columns":[
        {"label":"5h","path":"windows.5h","format":"used_of_limit","compare":"prev_success"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(current_body)),
        Some(&sample(previous_body)),
        &[],
        &opts(),
    );
    assert_eq!(cell(&view.blocks[0].body, 0, 0), "50 / 10K");
    assert_eq!(percent_cell(&view.blocks[0].body, 0, 0), "0.50% ▲ 新增");
}

#[test]
fn trend_block_is_hidden_when_there_are_not_enough_points() {
    let raw = r#"{"version":1,"blocks":[{"type":"trend","path":"$.used","limit":10}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(r#"{"used":42}"#)),
        None,
        &[(1, 42.0)],
        &opts(),
    );
    // 数据点不够画线：整块不显示，也不给用户任何提示。
    assert!(view.blocks.is_empty());
    assert!(view.warnings.is_empty(), "不该提示用户：{:?}", view.warnings);
}

#[test]
fn trend_points_are_normalized_into_unit_square() {
    let raw = r#"{"version":1,"blocks":[{"type":"trend","path":"$.used","limit":10}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(r#"{"used":3}"#)),
        None,
        &[(1_000, 1.0), (2_000, 2.0), (3_000, 3.0)],
        &opts(),
    );
    let points = view.blocks[0].body["points"].as_array().expect("points");
    assert_eq!(points.len(), 3);
    assert_eq!(points[0]["x"].as_f64(), Some(0.0));
    assert_eq!(points[2]["x"].as_f64(), Some(1.0));
    assert_eq!(points[0]["y"].as_f64(), Some(0.0));
    assert_eq!(points[2]["y"].as_f64(), Some(1.0));
}

#[test]
fn non_json_body_yields_warning_instead_of_panic() {
    let template = quota_template();
    let view = resolve(
        &template,
        Some(&sample("<html>502 Bad Gateway</html>")),
        None,
        &[],
        &opts(),
    );
    assert!(view.stale);
    assert!(view.blocks.is_empty());
    assert!(view
        .warnings
        .iter()
        .any(|message| message.contains("不是合法 JSON")));
}

#[test]
fn oversized_body_gets_truncation_hint() {
    let template = quota_template();
    // 故意留一个没闭合的 JSON：模拟「正文被 100KB 上限截断」的典型形态。
    let body = format!(
        "{{\"models\":[],\"padding\":\"{}\"",
        "x".repeat(100 * 1024)
    );
    let view = resolve(&template, Some(&sample(&body)), None, &[], &opts());
    assert!(
        view.warnings.iter().any(|message| message.contains("被截断")),
        "必须有截断提示: {:?}",
        view.warnings
    );
}

#[test]
fn resolve_card_only_returns_card_items() {
    let template = quota_template();
    let items = resolve_card(&template, Some(&sample(QUOTA_BODY)), &opts());
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].text, "1.81%");
}

#[test]
fn missing_paths_are_reported_but_do_not_fail_the_board() {
    let raw = r#"{"version":1,"blocks":[{"type":"table","path":"$.models","columns":[
        {"label":"缺失","path":"nope.deep"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(QUOTA_BODY)), None, &[], &opts());
    assert_eq!(cell(&view.blocks[0].body, 0, 0), "—");
}

#[test]
fn parse_rejects_wrong_version_and_bad_blocks() {
    assert!(parse_template(r#"{"version":2,"blocks":[]}"#).is_err());
    assert!(parse_template(r#"{"version":1}"#).is_err());
    assert!(parse_template(r#"{"version":1,"blocks":[]}"#).is_err());
    assert!(parse_template(r#"{"version":1,"blocks":[{"type":"nope"}]}"#).is_err());
    assert!(parse_template("不是 JSON").is_err());
}

#[test]
fn parse_reports_issue_path_for_bad_column() {
    let raw = r#"{"version":1,"blocks":[{"type":"table","path":"$","columns":[{"label":"x"}]}]}"#;
    let issues = parse_template(raw).expect_err("缺 path 的列必须被拒");
    assert!(
        issues.iter().any(|issue| issue.path == "blocks[0].columns[0]"),
        "错误定位必须精确: {:?}",
        issues
    );
}

#[test]
fn path_supports_numeric_keys_and_dotted_filter_values() {
    // 段名数字开头
    let segments = parse_path("windows.5h").expect("数字开头的段名");
    assert_eq!(segments.len(), 2);
    // 方括号里的值含点号，不能被切成两段
    let segments = parse_path("$.models[model=glm-5.3-flash].windows.5h").expect("含点号的值");
    assert_eq!(segments.len(), 4);
    // 通配符与下标
    assert_eq!(parse_path("$.items[*]").expect("通配").len(), 2);
    assert_eq!(parse_path("$.items[3]").expect("下标").len(), 2);
    // 根
    assert!(parse_path("$").expect("根").is_empty());
    // 非法
    assert!(parse_path("$.items[").is_err());
    assert!(parse_path("$.items[abc]").is_err());
}

#[test]
fn lookup_walks_objects_arrays_and_filters() {
    let root: serde_json::Value = serde_json::from_str(QUOTA_BODY).expect("json");
    let value = lookup(&root, "$.models[model=deepseek-v4-pro].windows.5h.limit")
        .expect("path ok")
        .expect("value");
    assert_eq!(value.as_f64(), Some(50_000_000.0));
    assert!(lookup(&root, "$.models[model=nope]").expect("ok").is_none());
    assert!(lookup(&root, "$.models[99]").expect("ok").is_none());
    assert!(lookup(&root, "$.[").is_err());
}

#[test]
fn numeric_at_returns_percent_for_used_of_limit() {
    // 3623988 / 200000000 = 1.811994%
    let value = numeric_at(
        QUOTA_BODY,
        "$.models[model=deepseek-flash].windows.5h",
        "used_of_limit",
        None,
    )
    .expect("数值");
    assert!((value - 1.811994).abs() < 1e-6, "得到 {value}");
}

#[test]
fn datetime_uses_local_offset_and_relative_day_words() {
    // 同一个 UTC 时刻，在 +08:00 下是 12-08 10:30（明天），在 UTC 下是 12-08 02:30。
    let raw = r#"{"version":1,"blocks":[{"type":"fields","fields":[{"label":"重置","path":"$.reset","format":"datetime"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let body = r#"{"reset":"2026-12-08T02:30:00Z"}"#;

    let beijing = RenderOpts {
        offset_minutes: 8 * 60,
        ..opts()
    };
    let view = resolve(&template, Some(&sample(body)), None, &[], &beijing);
    assert_eq!(view.blocks[0].body["items"][0]["text"], "明天 10:30");

    let utc = RenderOpts {
        offset_minutes: 0,
        ..opts()
    };
    let view = resolve(&template, Some(&sample(body)), None, &[], &utc);
    assert_eq!(view.blocks[0].body["items"][0]["text"], "明天 02:30");
}

#[test]
fn datetime_far_future_keeps_year() {
    let raw = r#"{"version":1,"blocks":[{"type":"fields","fields":[{"label":"重置","path":"$.reset","format":"datetime"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(r#"{"reset":"2027-01-01T00:00:00Z"}"#)),
        None,
        &[],
        &opts(),
    );
    assert_eq!(view.blocks[0].body["items"][0]["text"], "2027-01-01 08:00");
}

#[test]
fn auto_template_infers_fields_and_table() {
    let table_body = r#"[{"name":"a","count":1},{"name":"b","count":2}]"#;
    let (template, _) = parse_template(r#"{"version":1,"auto":true}"#).expect("auto 模板");
    let view = resolve(&template, Some(&sample(table_body)), None, &[], &opts());
    assert_eq!(view.blocks[0].kind, "table");
    assert_eq!(view.blocks[0].body["columns"][0], "name");
    assert_eq!(view.blocks[0].body["rows"].as_array().map(Vec::len), Some(2));

    let object_body = r#"{"a":1,"b":"x","nested":{"skip":true}}"#;
    let view = resolve(&template, Some(&sample(object_body)), None, &[], &opts());
    assert_eq!(view.blocks[0].kind, "fields");
    assert_eq!(view.blocks[0].body["items"].as_array().map(Vec::len), Some(2));
}

#[test]
fn infer_template_produces_parsable_draft() {
    for body in [QUOTA_BODY, r#"[{"a":1}]"#, r#""plain""#] {
        let draft = infer_template(body).expect("能推断");
        parse_template(&draft).expect("推断出来的模板必须能解析");
    }
}

#[test]
fn token_and_number_formats_are_stable() {
    let raw = r#"{"version":1,"blocks":[{"type":"fields","fields":[
        {"label":"t","path":"$.tokens","format":"token"},
        {"label":"n","path":"$.n","format":"number","precision":2}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(r#"{"tokens":3623988,"n":1234567.5}"#)),
        None,
        &[],
        &opts(),
    );
    assert_eq!(view.blocks[0].body["items"][0]["text"], "3.62M");
    assert_eq!(view.blocks[0].body["items"][0]["full"], "3,623,988");
    assert_eq!(view.blocks[0].body["items"][1]["text"], "1,234,567.50");
}

#[test]
fn tone_follows_percentage_thresholds() {
    let raw = r#"{"version":1,"blocks":[{"type":"table","path":"$.models","columns":[
        {"label":"5h","path":"windows.5h","format":"used_of_limit",
         "tones":[{"gte":80,"tone":"warn"},{"gte":100,"tone":"danger"}]}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let body = r#"{"models":[{"windows":{"5h":{"used":90,"limit":100}}},{"windows":{"5h":{"used":10,"limit":100}}}]}"#;
    let view = resolve(&template, Some(&sample(body)), None, &[], &opts());
    assert_eq!(view.blocks[0].body["rows"][0][0]["tone"], "warn");
    assert!(view.blocks[0].body["rows"][1][0]["tone"].is_null());
}

#[test]
fn sub_line_is_rendered_under_the_value() {
    let raw = r#"{"version":1,"blocks":[{"type":"fields","fields":[
        {"label":"5 小时","path":"$.used","format":"number",
         "subPath":"$.reset","subFormat":"datetime","subPrefix":"重置 "}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(r#"{"used":1234,"reset":"2026-12-08T02:30:00Z"}"#)),
        None,
        &[],
        &opts(),
    );
    let item = &view.blocks[0].body["items"][0];
    assert_eq!(item["text"], "1,234");
    assert_eq!(item["sub"], "重置 明天 10:30");
}

#[test]
fn parse_rejects_bad_sub_path() {
    let raw = r#"{"version":1,"blocks":[{"type":"fields","fields":[
        {"label":"x","path":"$.a","subPath":"$.b["}]}]}"#;
    let issues = parse_template(raw).expect_err("坏 subPath 必须被拒");
    assert!(
        issues.iter().any(|issue| issue.path == "blocks[0].fields[0].subPath"),
        "错误定位必须精确: {:?}",
        issues
    );
}

#[test]
fn missing_data_degrades_silently() {
    // 表格路径不是数组 → 整块不显示，没有提示。
    let raw = r#"{"version":1,"blocks":[{"type":"table","path":"$.nope","columns":[{"label":"x","path":"a"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(QUOTA_BODY)), None, &[], &opts());
    assert!(view.blocks.is_empty());
    assert!(view.warnings.is_empty(), "不该提示用户：{:?}", view.warnings);

    // 表格有行但所有值都取不到 → 仍是表格（显示 —），不报错。
    let raw = r#"{"version":1,"blocks":[{"type":"table","path":"$.models","columns":[{"label":"缺失","path":"nope.deep"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(r#"{"models":[{}]}"#)), None, &[], &opts());
    assert_eq!(cell(&view.blocks[0].body, 0, 0), "—");
    assert!(view.warnings.is_empty());

    // 空数组 → 表格整块不显示。
    let raw = r#"{"version":1,"blocks":[{"type":"table","path":"$.models","columns":[{"label":"模型","path":"model"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(r#"{"models":[]}"#)), None, &[], &opts());
    assert!(view.blocks.is_empty());
    assert!(view.warnings.is_empty());
}

#[test]
fn missing_card_items_are_hidden_not_flagged() {
    let raw = r#"{"version":1,"card":{"items":[
        {"label":"有","path":"$.a","format":"number"},
        {"label":"无","path":"$.missing","format":"number"}]},
      "blocks":[{"type":"fields","fields":[{"label":"a","path":"$.a"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(r#"{"a":1}"#)), None, &[], &opts());
    assert_eq!(view.card.len(), 1, "取不到值的徽标直接不显示");
    assert_eq!(view.card[0].label, "有");
    assert!(view.warnings.is_empty());
}

#[test]
fn status_block_is_hidden_when_path_missing() {
    let raw = r#"{"version":1,"blocks":[{"type":"status","path":"$.nope","format":"text"}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(r#"{"a":1}"#)), None, &[], &opts());
    assert!(view.blocks.is_empty());
    assert!(view.warnings.is_empty());
}

/// 硬要求：模板 + 脏数据怎么组合都不能 panic。
///
/// 这是「数据展示绝对不能报错」的底线测试：任何一条组合 panic 都算失败。
#[test]
fn resolve_never_panics_on_hostile_data() {
    let templates = [
        QUOTA_TEMPLATE,
        r#"{"version":1,"auto":true}"#,
        r#"{"version":1,"card":{"items":[{"label":"a","path":"$.a","format":"number"},{"label":"b","path":"a[0].b","format":"token","subPath":"a[0].c"}]},
           "blocks":[{"type":"kpi","fields":[{"path":"$.a","format":"number"}]},
                     {"type":"fields","auto":true},
                     {"type":"fields","fields":[{"path":"$.x","format":"enum","enum":{"a":{"label":"A","tone":"ok"}}}]},
                     {"type":"table","path":"$","autoColumns":true},
                     {"type":"table","path":"$.list","columns":[{"label":"c","path":"a.b","format":"percent","compare":"prev_success","tones":[{"gte":90,"tone":"danger"}]}]},
                     {"type":"status","path":"$.s","format":"bool"},
                     {"type":"trend","path":"$.n","limit":3},
                     {"type":"text","path":"$.t"},
                     {"type":"text","content":"固定文案"}]}"#,
        r#"{"version":1,"models":["nope"],"blocks":[{"type":"table","path":"$.list","columns":[{"label":"m","path":"m"},{"label":"w","path":"windows.5h","format":"used_of_limit"}]}]}"#,
    ];
    let bodies = [
        "null",
        "[]",
        "\"just a string\"",
        "123",
        "true",
        "{}",
        "{\"models\":null}",
        "{\"models\":[null]}",
        "{\"models\":[{\"model\":123,\"windows\":null}]}",
        "{\"models\":[{\"windows\":{\"5h\":{\"used\":\"abc\",\"limit\":-1}}}]}",
        "{\"list\":[null, 1, \"x\", {}, []]}",
        "{\"a\":{\"b\":{\"c\":[]}},\"s\":\"yes\",\"n\":\"not-a-number\",\"t\":null}",
        "{\"a\":-0.0,\"list\":[{\"a\":1e308,\"b\":-1e308}]}",
        "{\"模型\":\"中文键\",\"list\":[{\"a\":[1,2,3]}]}",
        "{\"deep\":[[[[[[[[[[1]]]]]]]]]]}",
        "不是 JSON",
        "",
    ];
    let mut deep = String::from("{\"a\":");
    for _ in 0..120 {
        deep.push_str("{\"a\":");
    }
    deep.push('1');
    for _ in 0..120 {
        deep.push('}');
    }
    deep.push('}');
    let bodies = [&bodies[..], &[deep.as_str()][..]].concat();

    for raw in templates {
        let (template, _) = match parse_template(raw) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
        for body in &bodies {
            for offset in [0i32, 8 * 60, -8 * 60, i32::MAX, i32::MIN] {
                let opts = RenderOpts {
                    offset_minutes: offset,
                    now_ms: 1_797_000_000_000,
                    body_limit_bytes: 100 * 1024,
                    stale: false,
                };
                let sample = Sample {
                    log_id: 1,
                    executed_at: 1_797_000_000_000,
                    status: Some(200),
                    duration_ms: Some(1),
                    body: Some((*body).to_string()),
                };
                let previous = Sample {
                    log_id: 2,
                    executed_at: 1_796_000_000_000,
                    status: Some(200),
                    duration_ms: Some(1),
                    body: Some("{\"a\":1,\"list\":[{\"m\":\"x\"}]}".to_string()),
                };
                let trend = [(1_796_000_000_000, 1.0), (1_797_000_000_000, f64::MAX)];
                // 只要不 panic、并且结果能序列化，就算通过。
                let view = resolve(&template, Some(&sample), Some(&previous), &trend, &opts);
                let _ = serde_json::to_value(&view).expect("看板结果必须可序列化");
                let _ = resolve_card(&template, Some(&sample), &opts);
            }
        }
    }
}

#[test]
fn template_that_is_valid_but_renders_nothing_stays_silent() {
    // 模板语法合法、但数据完全对不上：不显示任何块，也不留 warning。
    let raw = r#"{"version":1,"card":{"items":[{"label":"x","path":"$.nope"}]},
      "blocks":[{"type":"table","path":"$.nope","columns":[{"label":"a","path":"b"}]},
                {"type":"kpi","fields":[{"path":"$.nope"}]},
                {"type":"status","path":"$.nope"},
                {"type":"text","path":"$.nope"}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(&template, Some(&sample(r#"{"a":1}"#)), None, &[], &opts());
    assert!(view.blocks.is_empty());
    assert!(view.card.is_empty());
    assert!(view.warnings.is_empty(), "不该提示用户：{:?}", view.warnings);
}

#[test]
fn token_unit_zh_uses_wan_and_yi() {
    let raw = r#"{"version":1,"blocks":[{"type":"fields","fields":[
        {"label":"万","path":"$.a","format":"token","tokenUnit":"zh"},
        {"label":"亿","path":"$.b","format":"token","tokenUnit":"zh"},
        {"label":"整亿","path":"$.c","format":"token","tokenUnit":"zh"},
        {"label":"二十亿","path":"$.d","format":"token","tokenUnit":"zh"},
        {"label":"小额","path":"$.e","format":"token","tokenUnit":"zh"},
        {"label":"英文默认","path":"$.a","format":"token"},
        {"label":"组合","path":"$.f","format":"used_of_limit","tokenUnit":"zh"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let body = r#"{"a":71640000,"b":311750000,"c":400000000,"d":2000000000,"e":3623,
        "f":{"used":71640000,"limit":400000000}}"#;
    let view = resolve(&template, Some(&sample(body)), None, &[], &opts());
    let items = &view.blocks[0].body["items"];
    assert_eq!(items[0]["text"], "7.16千万");
    assert_eq!(items[1]["text"], "3.12亿");
    assert_eq!(items[2]["text"], "4亿");
    assert_eq!(items[3]["text"], "20亿");
    assert_eq!(items[4]["text"], "3.62千");
    // 不写 tokenUnit 时保持英文单位，向后兼容。
    assert_eq!(items[5]["text"], "71.64M");
    // used_of_limit 也吃同一套单位。
    assert_eq!(items[6]["text"], "7.16千万 / 4亿");
    assert_eq!(items[6]["percentText"], "17.91%");
    // 完整值仍然用千分位原始数字（悬停用）。
    assert_eq!(items[0]["full"], "71,640,000");
}

#[test]
fn token_unit_zh_handles_negative_and_zero() {
    let raw = r#"{"version":1,"blocks":[{"type":"fields","fields":[
        {"label":"零","path":"$.z","format":"token","tokenUnit":"zh"},
        {"label":"负","path":"$.n","format":"token","tokenUnit":"zh"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(r#"{"z":0,"n":-123456789}"#)),
        None,
        &[],
        &opts(),
    );
    assert_eq!(view.blocks[0].body["items"][0]["text"], "0");
    assert_eq!(view.blocks[0].body["items"][1]["text"], "-1.23亿");
}

#[test]
fn token_unit_supports_explicit_chinese_units() {
    let raw = r#"{"version":1,"blocks":[{"type":"fields","fields":[
        {"label":"个","path":"$.v","format":"token","tokenUnit":"ge"},
        {"label":"千","path":"$.v","format":"token","tokenUnit":"qian"},
        {"label":"万","path":"$.v","format":"token","tokenUnit":"wan"},
        {"label":"千万","path":"$.v","format":"token","tokenUnit":"qianwan"},
        {"label":"亿","path":"$.v","format":"token","tokenUnit":"yi"},
        {"label":"中文符号","path":"$.v","format":"token","tokenUnit":"亿"},
        {"label":"自动","path":"$.v","format":"token","tokenUnit":"zh"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(r#"{"v":71640000}"#)),
        None,
        &[],
        &opts(),
    );
    let items = &view.blocks[0].body["items"];
    assert_eq!(items[0]["text"], "71,640,000");
    assert_eq!(items[1]["text"], "71640千");
    assert_eq!(items[2]["text"], "7164万");
    assert_eq!(items[3]["text"], "7.16千万");
    assert_eq!(items[4]["text"], "0.72亿");
    assert_eq!(items[5]["text"], "0.72亿");
    assert_eq!(items[6]["text"], "7.16千万");
}

#[test]
fn token_unit_unknown_value_falls_back_to_english() {
    let raw = r#"{"version":1,"blocks":[{"type":"fields","fields":[
        {"label":"x","path":"$.v","format":"token","tokenUnit":"随便写的"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let view = resolve(
        &template,
        Some(&sample(r#"{"v":71640000}"#)),
        None,
        &[],
        &opts(),
    );
    assert_eq!(view.blocks[0].body["items"][0]["text"], "71.64M");
}
// ---------------------------------------------------------------------------
// date_progress：按当前日期算「已经过去多少」，不读响应字段
// ---------------------------------------------------------------------------

fn opts_at(iso: &str) -> RenderOpts {
    let now_ms = chrono::DateTime::parse_from_rfc3339(iso)
        .expect("now")
        .timestamp_millis();
    RenderOpts {
        offset_minutes: 8 * 60,
        now_ms,
        body_limit_bytes: 100 * 1024,
        stale: false,
    }
}

fn date_progress_template(scale: Option<&str>) -> ViewTemplate {
    let scale = match scale {
        Some(value) => format!(r#","scale":"{value}""#),
        None => String::new(),
    };
    let raw = format!(
        r#"{{"version":1,"blocks":[{{"type":"fields","title":"时间进度","fields":[{{"label":"本月","path":"$","format":"date_progress"{scale}}}]}}]}}"#
    );
    parse_template(&raw)
        .expect("date_progress 模板必须能解析")
        .0
}

/// 用户的口径：30 天的月份，15 号就是 50%。
#[test]
fn date_progress_matches_day_of_month_in_a_thirty_day_month() {
    let template = date_progress_template(None);
    let view = resolve(
        &template,
        Some(&sample("{}")),
        None,
        &[],
        &opts_at("2026-06-15T10:00:00+08:00"),
    );
    let item = &view.blocks[0].body["items"][0];
    assert_eq!(item["text"], "50.00%", "6 月 15 日 / 30 天 = 50%");
    assert_eq!(item["sub"], "第 15 天 / 共 30 天");
    assert_eq!(item["percent"], 50.0);
}

/// 月底最后一天算 100%，31 天的月份分母是 31（不是固定的 30）。
#[test]
fn date_progress_uses_the_real_month_length_and_hits_full_at_month_end() {
    let template = date_progress_template(None);
    let view = resolve(
        &template,
        Some(&sample("{}")),
        None,
        &[],
        &opts_at("2026-12-31T23:30:00+08:00"),
    );
    let item = &view.blocks[0].body["items"][0];
    assert_eq!(item["text"], "100.00%");
    assert_eq!(item["sub"], "第 31 天 / 共 31 天");

    // 同一天数换成 30 天的月份，百分比要跟着分母变。
    let view = resolve(
        &template,
        Some(&sample("{}")),
        None,
        &[],
        &opts_at("2026-11-30T12:00:00+08:00"),
    );
    assert_eq!(view.blocks[0].body["items"][0]["text"], "100.00%");
}

/// `scale` 可以换成周 / 天。
#[test]
fn date_progress_supports_week_and_day_windows() {
    // 2026-12-07 是周一
    let week = date_progress_template(Some("week"));
    let view = resolve(
        &week,
        Some(&sample("{}")),
        None,
        &[],
        &opts_at("2026-12-07T09:00:00+08:00"),
    );
    let item = &view.blocks[0].body["items"][0];
    assert_eq!(item["text"], "14.29%", "周一是 1/7");
    assert_eq!(item["sub"], "第 1 天 / 共 7 天");

    let day = date_progress_template(Some("day"));
    let view = resolve(
        &day,
        Some(&sample("{}")),
        None,
        &[],
        &opts_at("2026-12-07T12:00:00+08:00"),
    );
    let item = &view.blocks[0].body["items"][0];
    assert_eq!(item["text"], "50.00%", "12:00 是一天的一半");
    assert_eq!(item["sub"], "第 13 小时 / 共 24 小时");
}

/// 它不依赖响应字段：正文里什么都没有也能渲染（这是它和别的 format 最大的区别）。
#[test]
fn date_progress_renders_without_any_matching_response_field() {
    let template = date_progress_template(None);
    let view = resolve(
        &template,
        Some(&sample(r#"{"unrelated":1}"#)),
        None,
        &[],
        &opts_at("2026-06-01T00:00:01+08:00"),
    );
    assert_eq!(view.blocks[0].body["items"][0]["text"], "3.33%", "1/30");

    // 完全拿不到响应时，整块不渲染（与其它块一致），但不会 panic。
    let view = resolve(&template, None, None, &[], &opts_at("2026-06-15T10:00:00+08:00"));
    assert!(view.blocks.is_empty());
    assert!(view.stale);
}

/// 卡片徽标里也能用（只显示百分比）。
#[test]
fn date_progress_works_as_a_card_badge() {
    // blocks 必须有内容（解析器要求非空），这里放一个不参与断言的字段块。
    let raw = r#"{"version":1,"card":{"items":[{"label":"本月","path":"$","format":"date_progress"}]},"blocks":[{"type":"fields","fields":[{"label":"x","path":"$"}]}]}"#;
    let (template, _) = parse_template(raw).expect("模板可解析");
    let card = resolve_card(
        &template,
        Some(&sample("{}")),
        &opts_at("2026-06-15T10:00:00+08:00"),
    );
    assert_eq!(card.len(), 1);
    assert_eq!(card[0].text, "50.00%");
    assert_eq!(card[0].label, "本月");
    assert_eq!(card[0].sub.as_deref(), Some("第 15 天 / 共 30 天"));
}
