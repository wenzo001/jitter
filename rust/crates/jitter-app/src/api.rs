//! HTTP API：与 TypeScript 版同一路径、同一状态码、同一 JSON 字段。
//!
//! 前端不需要任何改动。

use crate::scheduler;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Query, Request};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json as AxumJson, Router};
use include_dir::{include_dir, Dir};
use serde::Deserialize;
use serde_json::{json, Value as Json};

/// 前端构建产物（web/dist），编译时嵌入单文件二进制。
static WEB_DIST: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/../../../web/dist");

use jitter_core::types::JsonMap;

use jitter_core::backup;
use jitter_core::config::get_active_config;
use jitter_core::curl_parser::parse_curl_command;
use jitter_core::db::{self, NewTaskInput, RequestParts};
use jitter_core::executor;
use jitter_core::metrics::get_metrics_report;
use jitter_core::request_draft;
use jitter_core::schedule::{build_schedule, schedule_of, StoredSchedule};
use jitter_core::system;
use jitter_core::testbench::{
    run_test_bench_resolved, ResolvedBenchRequests, TestBenchResult, TestBenchSummary, TestStep,
};
use jitter_core::updater;

use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::content_migration::RESTORE_GATE;
use crate::ACTUAL_PORT;

/// 进程启动时刻（健康检查里回报运行时长）。
static STARTED_AT: OnceLock<Instant> = OnceLock::new();

struct TransitionRegistry {
    draining: bool,
    pending: Vec<tokio::task::JoinHandle<()>>,
}

/// 全局登记的独立状态转换任务：请求 future 取消后它们仍在收尾，
/// 关停路径用 `drain_task_transitions` 等这些任务结束。
static PENDING_TRANSITIONS: Mutex<TransitionRegistry> = Mutex::new(TransitionRegistry {
    draining: false,
    pending: Vec::new(),
});

/// 结果筛选模式下一次最多返回多少条记录。
///
/// 筛选（如「只看成功」）的诉求是「一次看完，不要再点加载更多」，
/// 所以筛选模式不再按页翻，直接把匹配的全部记录取回来；
/// 不筛选时仍按 `logsPageSize` 分页，避免一屏几千条把界面拖慢。
const FILTERED_LOG_LIMIT: i64 = 5000;
const TIME_RANGE_LOG_PAGE_SIZE: i64 = 500;

fn started_at() -> Instant {
    *STARTED_AT.get_or_init(Instant::now)
}

/// 最近一次服务端错误（时间 + 原因），健康检查里回报，方便界面提示用户。
static LAST_ERROR: OnceLock<Mutex<Option<(i64, String)>>> = OnceLock::new();

fn last_error_slot() -> &'static Mutex<Option<(i64, String)>> {
    LAST_ERROR.get_or_init(|| Mutex::new(None))
}

/// 记录最近一次**服务端**错误（只保留最近一条）。
///
/// 只有 5xx 才会让界面进入「后台降级」状态；4xx 多半是请求本身的问题
/// （比如查一张刚被删掉的表），把它算成后台故障会让横幅一直挂着，误导用户。
fn record_error(message: &str) {
    let mut guard = last_error_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some((executor::now_ms(), message.to_string()));
    tracing::error!("接口错误: {message}");
}

/// 记录一次 4xx（客户端请求有误）：只写日志，不改变「后台降级」状态。
fn record_client_error(message: &str) {
    tracing::warn!("请求有误: {message}");
}

/// 启动期错误（例如配置文件损坏）：让界面在健康检查里看到，用户知道该去修什么。
pub fn set_startup_error(message: &str) {
    record_error(message);
}

/// 按状态码决定要不要算作「后台故障」。
fn record_by_status(status: StatusCode, message: &str) {
    if status.is_server_error() {
        record_error(message);
    } else {
        record_client_error(message);
    }
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response {
    let message = message.into();
    record_by_status(status, &message);
    (status, AxumJson(json!({ "error": message }))).into_response()
}

/// 带处理建议的错误响应：界面可以直接把 hint 展示给用户，告诉他下一步怎么做。
fn error_response_with_hint(
    status: StatusCode,
    message: impl Into<String>,
    hint: impl Into<String>,
) -> Response {
    let message = message.into();
    let hint = hint.into();
    record_by_status(status, &message);
    (status, AxumJson(json!({ "error": message, "hint": hint }))).into_response()
}

fn bad_request(message: impl Into<String>) -> Response {
    error_response(StatusCode::BAD_REQUEST, message)
}

fn bad_request_with_field(message: impl Into<String>, field: &'static str) -> Response {
    let message = message.into();
    record_by_status(StatusCode::BAD_REQUEST, &message);
    (
        StatusCode::BAD_REQUEST,
        AxumJson(json!({
            "error": message,
            "code": "TASK_CURL_INVALID",
            "field": field
        })),
    )
        .into_response()
}

fn not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "任务不存在")
}

fn conflict(message: impl Into<String>) -> Response {
    error_response(StatusCode::CONFLICT, message)
}

/// headers 字段：文本（`Name: value` 每行一条）或 JSON 对象。
enum HeadersInput {
    Lines(String),
    Map(JsonMap),
}

fn headers_input(value: Option<&Json>) -> Result<Option<HeadersInput>, String> {
    let Some(value) = value else { return Ok(None) };
    match value {
        Json::Null => Ok(None),
        Json::String(text) if text.is_empty() => Ok(None),
        Json::String(text) => Ok(Some(HeadersInput::Lines(text.clone()))),
        Json::Object(map) => {
            for (name, header_value) in map {
                if !header_value.is_string() {
                    return Err(format!("Header {name} 的值必须是字符串"));
                }
            }
            Ok(Some(HeadersInput::Map(map.clone())))
        }
        _ => Err("Headers 必须是文本或 JSON 对象".to_string()),
    }
}

fn to_boolean(value: Option<&Json>) -> bool {
    match value {
        Some(Json::Bool(true)) => true,
        Some(value)
            if value == &Json::from(1)
                || value == &Json::from("1")
                || value == &Json::from("true") =>
        {
            true
        }
        _ => false,
    }
}

fn parse_expect_status(value: Option<&Json>, label: &str) -> Result<Option<i64>, String> {
    let Some(value) = value else { return Ok(None) };
    if value.is_null() || value == &Json::from("") {
        return Ok(None);
    }
    let parsed = value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.parse::<i64>().ok()));
    match parsed {
        Some(status) if (100..=599).contains(&status) => Ok(Some(status)),
        _ => Err(format!("{label}必须是 100–599 的整数")),
    }
}

fn parse_expect_expr(value: Option<&Json>, label: &str) -> Result<Option<String>, String> {
    let Some(value) = value else { return Ok(None) };
    if value.is_null() {
        return Ok(None);
    }
    let Some(text) = value.as_str() else {
        return Err(format!("{label}必须是字符串"));
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Some(error) = jitter_core::condition::validate_condition(trimmed) {
        return Err(format!("{label}无效：{error}"));
    }
    Ok(Some(trimmed.to_string()))
}

fn request_parts(spec: &jitter_core::types::RequestSpec) -> RequestParts {
    RequestParts {
        url: spec.url.clone(),
        method: spec.method.clone(),
        headers: Some(Json::Object(spec.headers.clone()).to_string()),
        body: spec.body.clone(),
        options: spec
            .options
            .as_ref()
            .map(|options| serde_json::to_string(options).unwrap_or_else(|_| "{}".to_string())),
    }
}

#[derive(Debug)]
struct TaskInputError {
    message: String,
    field: Option<&'static str>,
}

impl TaskInputError {
    fn field(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            field: Some(field),
        }
    }
}

impl From<String> for TaskInputError {
    fn from(message: String) -> Self {
        Self {
            message,
            field: None,
        }
    }
}

impl From<&str> for TaskInputError {
    fn from(message: &str) -> Self {
        Self {
            message: message.to_string(),
            field: None,
        }
    }
}

/// 解析可选的请求选项对象（camelCase `RequestOptions`：timeoutMs / proxy /
/// proxyAuthorization / redirect / insecure）。旧客户端不传时完全不参与。
fn parse_task_request_options(value: &Json) -> Result<jitter_core::types::RequestOptions, String> {
    if !value.is_object() {
        return Err("请求选项必须是 JSON 对象".to_string());
    }
    let options = serde_json::from_value::<jitter_core::types::RequestOptions>(value.clone())
        .map_err(|error| format!("请求选项无效：{error}"))?;
    if options.timeout_ms.is_some_and(|timeout| timeout < 0) {
        return Err("请求选项 timeoutMs 不能是负数".to_string());
    }
    Ok(options)
}

/// 把可选的新字段（request_options / precheck_options / notify_options）写入构造出的
/// `RequestSpec.options`；随后 `request_parts` 会序列化进任务列，正式执行沿用同一选项。
fn apply_task_request_options(
    spec: &mut jitter_core::types::RequestSpec,
    object: &JsonMap,
    key: &str,
    field: &'static str,
) -> Result<(), TaskInputError> {
    let Some(value) = object.get(key) else {
        return Ok(());
    };
    if value.is_null() {
        return Ok(());
    }
    let options =
        parse_task_request_options(value).map_err(|message| TaskInputError::field(field, message))?;
    spec.options = Some(options);
    Ok(())
}

/// 把 API 载荷解析成 NewTaskInput（与 TS 版 parseTaskInput 逐步对齐：
/// 扁平的 notify_*/precheck_* 字段、文本或对象型 headers、全部校验规则）。
fn parse_task_input(body: &Json) -> Result<NewTaskInput, TaskInputError> {
    let object = body
        .as_object()
        .ok_or_else(|| "请求体必须是 JSON 对象".to_string())?;

    let name = object
        .get("name")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "请填写任务名称".to_string())?
        .to_string();
    if name.chars().count() > 200 {
        return Err("任务名称不能超过 200 个字符".into());
    }

    // 调度：一套载荷覆盖三种模式（build_schedule 负责全部校验）。
    let schedule_fields = JsonMap::from_iter([
        (
            "schedule_kind".to_string(),
            object.get("schedule_kind").cloned().unwrap_or(Json::Null),
        ),
        (
            "window_start".to_string(),
            Json::String(
                object
                    .get("window_start")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string(),
            ),
        ),
        (
            "window_end".to_string(),
            Json::String(
                object
                    .get("window_end")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string(),
            ),
        ),
        (
            "daily_jitter_minutes".to_string(),
            object
                .get("daily_jitter_minutes")
                .cloned()
                .unwrap_or(Json::Null),
        ),
        (
            "interval_seconds".to_string(),
            object
                .get("interval_seconds")
                .cloned()
                .unwrap_or(Json::Null),
        ),
        (
            "interval_jitter_seconds".to_string(),
            object
                .get("interval_jitter_seconds")
                .cloned()
                .unwrap_or(Json::Null),
        ),
        (
            "interval_start_at".to_string(),
            object
                .get("interval_start_at")
                .cloned()
                .unwrap_or(Json::Null),
        ),
    ]);
    let schedule = build_schedule(&schedule_fields).map_err(|error| error.0)?;
    let is_daily = schedule.kind == jitter_core::schedule::ScheduleKind::Daily;
    let window_start = if is_daily {
        object
            .get("window_start")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    } else {
        String::new()
    };
    let window_end = if is_daily {
        object
            .get("window_end")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    } else {
        String::new()
    };

    // 请求：curl 文本优先，否则结构化字段。
    let has_curl = object
        .get("curl")
        .and_then(|value| value.as_str())
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false);
    let mode = match object.get("mode").and_then(|value| value.as_str()) {
        Some("structured") => "structured",
        Some("curl") => "curl",
        _ => {
            if has_curl {
                "curl"
            } else {
                "structured"
            }
        }
    };

    let (mut spec, curl_command): (jitter_core::types::RequestSpec, Option<String>) = if mode == "curl"
    {
        let curl = object
            .get("curl")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| "请粘贴 curl 命令".to_string())?;
        (
            parse_curl_command(curl)
                .map_err(|error| TaskInputError::field("curl", error.0))?,
            Some(curl.to_string()),
        )
    } else {
        let url = object
            .get("url")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "请填写 URL".to_string())?
            .to_string();
        if let Some(body_value) = object.get("body") {
            if !body_value.is_null() && body_value.as_str().is_none() {
                return Err("Body 必须是字符串".into());
            }
        }
        let headers = headers_input(object.get("headers"))?;
        let (header_map, header_lines) = match headers {
            Some(HeadersInput::Map(map)) => (Some(map), None),
            Some(HeadersInput::Lines(text)) => (None, Some(text)),
            None => (None, None),
        };
        let structured = jitter_core::curl_parser::StructuredRequestInput {
            url,
            method: object
                .get("method")
                .and_then(|value| value.as_str())
                .map(str::to_string),
            headers: header_map,
            header_lines,
            body: object
                .get("body")
                .and_then(|value| value.as_str())
                .map(str::to_string),
        };
        (
            jitter_core::curl_parser::normalize_structured(&structured).map_err(|error| error.0)?,
            None,
        )
    };
    // 新前端可选传固定请求选项（camelCase RequestOptions）；旧客户端不传不受影响。
    apply_task_request_options(&mut spec, object, "request_options", "request_options")?;

    // 通知：notify_enabled → 必须填 notify_curl。
    let notify_enabled = to_boolean(object.get("notify_enabled"));
    let mut notify_curl: Option<String> = None;
    let mut notify_request: Option<RequestParts> = None;
    if notify_enabled {
        let curl = object
            .get("notify_curl")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| "启用通知时必须填写通知 curl".to_string())?;
        notify_curl = Some(curl.to_string());
        let mut notify_spec = parse_curl_command(curl)
            .map_err(|error| TaskInputError::field("notifyCurl", error.0))?;
        apply_task_request_options(
            &mut notify_spec,
            object,
            "notify_options",
            "notify_options",
        )?;
        notify_request = Some(request_parts(&notify_spec));
    }

    // 命中条件与通知无关：决定每次执行记录的「命中」标记。
    let expect_status = parse_expect_status(object.get("expect_status"), "期望状态码")?;
    let expect_body = match object.get("expect_body") {
        Some(value) if !value.is_null() => {
            let text = value
                .as_str()
                .ok_or_else(|| "期望响应体必须是字符串".to_string())?;
            if text.is_empty() {
                None
            } else {
                Some(text.to_string())
            }
        }
        _ => None,
    };
    let expect_expr = parse_expect_expr(object.get("expect_expr"), "条件表达式")?;

    // 执行前判断：本地条件（星期 / 时段）与/或前置 curl。
    let precheck_enabled = to_boolean(object.get("precheck_enabled"));
    let precheck_weekdays = if precheck_enabled {
        jitter_core::guard::parse_weekdays(object.get("precheck_weekdays"))
            .map_err(|error| error.0)?
    } else {
        None
    };
    let precheck_time = if precheck_enabled {
        jitter_core::guard::parse_time_range(
            object.get("precheck_time_start"),
            object.get("precheck_time_end"),
        )
        .map_err(|error| error.0)?
    } else {
        None
    };
    let mut precheck_curl: Option<String> = None;
    let mut precheck_request: Option<RequestParts> = None;
    if precheck_enabled {
        if let Some(curl) = object
            .get("precheck_curl")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            precheck_curl = Some(curl.to_string());
            let mut precheck_spec = parse_curl_command(curl)
                .map_err(|error| TaskInputError::field("condCurl", error.0))?;
            apply_task_request_options(
                &mut precheck_spec,
                object,
                "precheck_options",
                "precheck_options",
            )?;
            precheck_request = Some(request_parts(&precheck_spec));
        } else if let Some(url) = object
            .get("precheck_url")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            let headers = headers_input(object.get("precheck_headers"))?;
            let (header_map, header_lines) = match headers {
                Some(HeadersInput::Map(map)) => (Some(map), None),
                Some(HeadersInput::Lines(text)) => (None, Some(text)),
                None => (None, None),
            };
            let structured = jitter_core::curl_parser::StructuredRequestInput {
                url: url.to_string(),
                method: object
                    .get("precheck_method")
                    .and_then(|value| value.as_str())
                    .map(str::to_string),
                headers: header_map,
                header_lines,
                body: object
                    .get("precheck_body")
                    .and_then(|value| value.as_str())
                    .map(str::to_string),
            };
            let mut precheck_spec = jitter_core::curl_parser::normalize_structured(&structured)
                .map_err(|error| error.0)?;
            apply_task_request_options(
                &mut precheck_spec,
                object,
                "precheck_options",
                "precheck_options",
            )?;
            precheck_request = Some(request_parts(&precheck_spec));
        }
    }
    let precheck_expect_status = if precheck_enabled {
        parse_expect_status(object.get("precheck_expect_status"), "条件检查的期望状态码")?
    } else {
        None
    };
    let precheck_expr = if precheck_enabled {
        parse_expect_expr(object.get("precheck_expr"), "前置条件表达式")?
    } else {
        None
    };
    let precheck_require_ac = precheck_enabled && to_boolean(object.get("precheck_require_ac"));
    let precheck_require_network =
        precheck_enabled && to_boolean(object.get("precheck_require_network"));
    let precheck_ip_pattern = if precheck_enabled {
        jitter_core::guard::parse_ip_pattern(object.get("precheck_ip_pattern"))
            .map_err(|error| error.0)?
    } else {
        None
    };
    let precheck_day_type = if precheck_enabled {
        jitter_core::guard::parse_day_type(object.get("precheck_day_type"))
            .map_err(|error| error.0)?
            .map(|value| value.as_str().to_string())
    } else {
        None
    };
    let run_on_startup = to_boolean(object.get("run_on_startup"));

    // 这个任务自己的日志保留天数：null / 缺省 = 跟随全局设置，0 = 永久保留。
    let log_retention_days = match object.get("log_retention_days") {
        None | Some(Json::Null) => None,
        Some(value) => {
            let Some(days) = value.as_i64() else {
                return Err("日志保留天数必须是数字（null 表示跟随全局设置）".into());
            };
            if !(0..=3650).contains(&days) {
                return Err("日志保留天数必须在 0（永久）到 3650 天之间".into());
            }
            Some(days)
        }
    };

    if precheck_enabled {
        let has_local =
            precheck_weekdays.is_some() || precheck_time.is_some() || precheck_day_type.is_some();
        let has_host =
            precheck_require_ac || precheck_require_network || precheck_ip_pattern.is_some();
        if !has_local && !has_host && precheck_request.is_none() {
            return Err(
                "启用执行条件时，至少配置本地条件（星期 / 时段 / 工作日 / 电源 / 网络 / 本机 IP）或条件检查 curl 之一"
                    .into(),
            );
        }
        if precheck_request.is_none()
            && (precheck_expect_status.is_some() || precheck_expr.is_some())
        {
            return Err("配置了条件状态码或表达式时，必须填写条件检查 curl".into());
        }
    }

    let status = match object.get("status").and_then(|value| value.as_str()) {
        None | Some("active") => None,
        Some("stopped") => Some("stopped".to_string()),
        Some(_) => return Err("任务状态只能是 active 或 stopped".into()),
    };

    let view_enabled = object
        .get("view_enabled")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let view_template_id = object
        .get("view_template_id")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let view_card_fields = match object.get("view_card_fields") {
        None | Some(Json::Null) => None,
        Some(Json::Array(items)) => {
            let mut fields: Vec<String> = Vec::new();
            for item in items {
                let Some(text) = item.as_str().map(str::trim).filter(|text| !text.is_empty()) else {
                    return Err(TaskInputError::field(
                        "view_card_fields",
                        "卡片指标必须是字符串数组",
                    ));
                };
                if !fields.iter().any(|existing| existing == text) {
                    fields.push(text.to_string());
                }
            }
            if fields.len() > 3 {
                return Err(TaskInputError::field(
                    "view_card_fields",
                    "任务卡最多显示 3 个指标",
                ));
            }
            Some(fields)
        }
        Some(_) => {
            return Err(TaskInputError::field(
                "view_card_fields",
                "卡片指标必须是字符串数组",
            ))
        }
    };
    // 模板：用户直接在任务里填 JSON（推荐），或引用模板库里的模板。
    let view_template = match object.get("view_template") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => {
            let text = text.trim();
            if text.is_empty() {
                None
            } else {
                match jitter_core::view::parse_template(text) {
                    Ok(_) => Some(text.to_string()),
                    Err(issues) => {
                        return Err(TaskInputError::field(
                            "view_template",
                            format!("展示模板有问题：{}", issue_messages(&issues).join("；")),
                        ))
                    }
                }
            }
        }
        Some(_) => {
            return Err(TaskInputError::field(
                "view_template",
                "展示模板必须是 JSON 文本",
            ))
        }
    };
    if !view_enabled && (view_template_id.is_some() || view_card_fields.is_some() || view_template.is_some()) {
        return Err(TaskInputError::field(
            "view_enabled",
            "未开启数据展示时不能设置模板",
        ));
    }

    Ok(NewTaskInput {
        name,
        status,
        curl_command,
        request: request_parts(&spec),
        window_start,
        window_end,
        daily_jitter_minutes: Some(schedule.jitter_minutes).filter(|_| is_daily),
        schedule_kind: Some(schedule.kind.as_str().to_string()),
        interval_seconds: schedule.interval_seconds,
        interval_jitter_seconds: Some(schedule.interval_jitter_seconds),
        interval_start_at: schedule.start_at,
        notify_enabled,
        notify_curl_command: notify_curl,
        notify_request,
        expect_status,
        expect_body,
        expect_expr,
        precheck_enabled,
        precheck_curl_command: precheck_curl,
        precheck_request,
        precheck_expect_status,
        precheck_expr,
        precheck_weekdays,
        precheck_time_start: precheck_time.as_ref().map(|(start, _)| start.clone()),
        precheck_time_end: precheck_time.as_ref().map(|(_, end)| end.clone()),
        precheck_require_ac,
        precheck_require_network,
        precheck_ip_pattern,
        precheck_day_type,
        log_retention_days,
        run_on_startup,
        view_enabled,
        view_template_id,
        view_template,
        view_card_fields,
    })
}

/// 上一次执行的结果归类：`success` 成功 / `condition_miss` 请求成功但未满足成功条件 / `failed` 失败。
fn last_run_view(row: &db::LogSummary) -> Json {
    let request_ok = row.error.is_none()
        && row
            .response_status
            .map(|status| (200..300).contains(&status))
            .unwrap_or(false);
    let succeeded = row.matched == Some(1) || (row.matched.is_none() && request_ok);
    let outcome = if succeeded {
        "success"
    } else if !request_ok {
        "failed"
    } else {
        "condition_miss"
    };
    json!({
        "id": row.id,
        "executedAt": row.executed_at,
        "outcome": outcome,
        "status": row.response_status,
        "durationMs": row.duration_ms,
        "error": row.error,
        "matched": row.matched,
        "runSource": row.run_source,
        "kind": row.kind,
    })
}

/// 任务行 → 前端视图（运行中状态、调度错误与描述等派生字段）。
fn task_view(task: &db::TaskRow) -> Json {
    task_view_inner(task, true)
}

fn task_view_inner(task: &db::TaskRow, with_view_card: bool) -> Json {
    let stored = StoredSchedule {
        schedule_kind: Some(task.schedule_kind.clone()),
        window_start: Some(task.window_start.clone()),
        window_end: Some(task.window_end.clone()),
        daily_jitter_minutes: Some(task.daily_jitter_minutes),
        interval_seconds: task.interval_seconds,
        interval_jitter_seconds: Some(task.interval_jitter_seconds),
        interval_start_at: task.interval_start_at,
    };
    let (description, schedule_error) = match schedule_of(&stored) {
        Ok(spec) => (jitter_core::schedule::describe_schedule(&spec), None),
        Err(error) => ("定时执行".to_string(), Some(error.0)),
    };
    let running = scheduler::running_tasks();
    let started_at = running.get(&task.id).copied();
    let mut view = serde_json::to_value(task).unwrap_or(Json::Null);
    if let Some(object) = view.as_object_mut() {
        object.insert(
            "schedule_description".to_string(),
            Json::String(description),
        );
        object.insert("running".to_string(), Json::Bool(started_at.is_some()));
        object.insert(
            "running_since".to_string(),
            started_at.map(Json::from).unwrap_or(Json::Null),
        );
        object.insert(
            "schedule_error".to_string(),
            schedule_error.map(Json::String).unwrap_or(Json::Null),
        );
        // 上一次执行：时间与成功/失败，任务列表用它做醒目标记。
        let last_run = db::get_last_task_log(&task.id)
            .ok()
            .flatten()
            .map(|row| last_run_view(&row))
            .unwrap_or(Json::Null);
        object.insert("last_run".to_string(), last_run);
        // 数据展示任务：把模板里的关键指标算好塞进来，列表不用逐任务再请求。
        if task.view_enabled != 0 && with_view_card {
            let (card, card_error) = view_card_of(task);
            object.insert("view_card".to_string(), card.unwrap_or(Json::Null));
            object.insert(
                "view_card_error".to_string(),
                card_error.map(Json::String).unwrap_or(Json::Null),
            );
        }
    }
    view
}

/// 读一个任务：数据库调用一律放进 `db::blocking` 的串行闭包，async 侧只拿行数据。
///
/// 调用方按各自的旧语义映射错误（有的把读失败算成「不存在」，有的算 500）。
async fn read_task(id: String) -> Result<Option<db::TaskRow>, db::DbError> {
    db::blocking(move || db::get_task(&id)).await
}

/// 用已经读到的任务行回一个 `{ task }` 视图。
///
/// `task_view` 还要读「上一次执行」，所以它只能在阻塞闭包里跑。
async fn task_view_response(task: db::TaskRow) -> Response {
    match db::blocking(move || Ok(task_view(&task))).await {
        Ok(view) => AxumJson(json!({ "task": view })).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

/// 调度器写回（`next_run_at` / `updated_at`）之后重读任务，保证创建/更新响应里的版本
/// 就是 DB 当前版本；否则客户端拿响应里的 `updated_at` 立刻做下一次同步会 409。
/// 回读失败时退回已构造的视图（不因读放大把已成功的写入报成失败）。
async fn task_view_after_schedule(task_id: &str, fallback: Json) -> Json {
    let read_id = task_id.to_string();
    match db::blocking(move || Ok(db::get_task(&read_id)?.map(|task| task_view(&task)))).await {
        Ok(Some(view)) => view,
        _ => fallback,
    }
}

async fn list_tasks() -> Response {
    match db::blocking(|| {
        let tasks = db::list_tasks()?;
        // 性能护栏：只给前 VIEW_CARD_CAP 个展示任务算徽标，超出的等用户点开再看。
        Ok(tasks
            .iter()
            .enumerate()
            .map(|(index, task)| task_view_inner(task, index < VIEW_CARD_CAP))
            .collect::<Vec<_>>())
    })
    .await
    {
        Ok(views) => AxumJson(json!({ "tasks": views })).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

// ---------------------------------------------------------------------------
// 数据展示（模板看板）
// ---------------------------------------------------------------------------

/// 列表里最多给多少个展示任务算卡片徽标。
const VIEW_CARD_CAP: usize = 20;
/// 卡片结果缓存时长（毫秒）。
///
/// 实测 20 个展示任务时冷算约 70ms、命中缓存约 3ms。缓存键里带了
/// 「最近一次成功日志 id + 模板 token」，新日志/模板改动会自然失效，
/// 所以 TTL 可以放宽到 30 秒，把冷算摊薄，而不会显示过期数据。
const VIEW_CACHE_TTL_MS: u128 = 30_000;

struct ViewCacheEntry {
    at: Instant,
    value: Json,
}

fn view_cache() -> &'static Mutex<std::collections::HashMap<String, ViewCacheEntry>> {
    static CACHE: OnceLock<Mutex<std::collections::HashMap<String, ViewCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn view_cache_get(key: &str) -> Option<Json> {
    let mut guard = view_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let fresh = guard
        .get(key)
        .map(|entry| entry.at.elapsed().as_millis() < VIEW_CACHE_TTL_MS)
        .unwrap_or(false);
    if fresh {
        return guard.get(key).map(|entry| entry.value.clone());
    }
    guard.remove(key);
    None
}

fn view_cache_put(key: String, value: Json) {
    let mut guard = view_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.len() > 256 {
        guard.clear();
    }
    guard.insert(key, ViewCacheEntry { at: Instant::now(), value });
}

/// 看板渲染兜底：模板/数据再离谱也不允许 panic 冒到 HTTP 层。
///
/// 渲染是纯旁路，失败最多是「这块不显示」，绝不能把任务列表、看板接口
/// 甚至整个进程搞挂（release 是 panic=unwind，但仍会变成连接错误）。
fn guard_view<T>(fallback: T, render: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(render)) {
        Ok(value) => value,
        Err(_) => {
            tracing::error!("看板渲染发生 panic，已降级为空结果（不影响任务执行）");
            fallback
        }
    }
}

#[cfg(test)]
mod guard_view_tests {
    use super::guard_view;

    #[test]
    fn rendering_panic_is_swallowed() {
        // 模板渲染是纯旁路：panic 只能降级，不能把接口/进程搞挂。
        let value = guard_view(0, || panic!("模板渲染炸了"));
        assert_eq!(value, 0);
    }

    #[test]
    fn normal_rendering_passes_through() {
        assert_eq!(guard_view(0, || 42), 42);
    }
}
/// 渲染失败时的空看板：前端会安静地不显示任何块。
fn empty_view_payload() -> Json {
    json!({
        "enabled": true,
        "template": Json::Null,
        "sample": Json::Null,
        "card": [],
        "blocks": [],
        "warnings": [],
        "stale": true,
    })
}
/// 稳定内容哈希：给「内联模板快照」做缓存键，避免「长度相同但内容不同」串缓存。
fn content_hash(text: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}
fn render_opts() -> jitter_core::view::RenderOpts {
    let config = get_active_config();
    jitter_core::view::RenderOpts {
        offset_minutes: jitter_core::view::local_offset_minutes(),
        now_ms: executor::now_ms(),
        body_limit_bytes: config.log_body_limit_bytes,
        stale: false,
    }
}

fn issue_messages(issues: &[jitter_core::view::TemplateIssue]) -> Vec<String> {
    issues
        .iter()
        .map(|issue| format!("{}：{}", issue.path, issue.message))
        .collect()
}

struct EffectiveTemplate {
    template: jitter_core::view::ViewTemplate,
    id: Option<String>,
    name: Option<String>,
    builtin: bool,
    /// 缓存键的一部分：模板内容变了，缓存自然失效。
    token: String,
    warnings: Vec<String>,
}

/// 任务实际生效的模板：引用的模板库 → 保存时的快照 → 自动推断。
fn load_effective_template(task: &db::TaskRow) -> Result<EffectiveTemplate, String> {
    let mut warnings: Vec<String> = Vec::new();
    if let Some(template_id) = task.view_template_id.as_deref() {
        match db::get_view_template(template_id) {
            Ok(Some(row)) => match jitter_core::view::parse_template(&row.template) {
                Ok((template, issues)) => {
                    return Ok(EffectiveTemplate {
                        template,
                        id: Some(row.id.clone()),
                        name: Some(row.name.clone()),
                        builtin: row.builtin == 1,
                        token: format!("{}:{}", row.id, row.updated_at),
                        warnings: issue_messages(&issues),
                    });
                }
                Err(_issues) => warnings.push(format!(
                    "模板「{}」内容有问题，已改用保存时的副本",
                    row.name
                )),
            },
            Ok(None) => warnings.push("引用的模板已被删除，正在使用保存时的副本".to_string()),
            Err(error) => warnings.push(format!("读取模板失败：{}", error.0)),
        }
    }
    if let Some(snapshot) = task.view_template.as_deref() {
        if let Ok((template, _issues)) = jitter_core::view::parse_template(snapshot) {
            let name = template
                .name
                .clone()
                .unwrap_or_else(|| "自定义模板".to_string());
            return Ok(EffectiveTemplate {
                template,
                id: None,
                name: Some(name),
                builtin: false,
                token: format!("snapshot:{}", content_hash(snapshot)),
                warnings,
            });
        }
        warnings.push("保存时的模板副本也解析失败".to_string());
    }
    let (template, _) = jitter_core::view::parse_template(r#"{"version":1,"auto":true}"#)
        .map_err(|issues| issue_messages(&issues).join("；"))?;
    warnings.push("没有可用的模板，已回退到自动推断".to_string());
    Ok(EffectiveTemplate {
        template,
        id: Some(jitter_core::view::BUILTIN_AUTO_ID.to_string()),
        name: Some("自动推断".to_string()),
        builtin: true,
        token: "auto".to_string(),
        warnings,
    })
}

fn selected_card_fields(task: &db::TaskRow) -> Option<Vec<String>> {
    let raw = task.view_card_fields.as_deref()?;
    let value: Json = serde_json::from_str(raw).ok()?;
    let fields: Vec<String> = value
        .as_array()?
        .iter()
        .filter_map(|item| item.as_str())
        .map(str::to_string)
        .collect();
    if fields.is_empty() {
        None
    } else {
        Some(fields)
    }
}

/// 只算任务卡徽标（列表用）。
fn view_card_of(task: &db::TaskRow) -> (Option<Json>, Option<String>) {
    // 渲染失败绝不能影响任务列表：panic 也只降级成「没有徽标」。
    guard_view((None, None), || view_card_of_inner(task))
}

fn view_card_of_inner(task: &db::TaskRow) -> (Option<Json>, Option<String>) {
    let effective = match load_effective_template(task) {
        Ok(effective) => effective,
        Err(message) => return (None, Some(message)),
    };
    let latest = match db::success_log_samples(&task.id, 1) {
        Ok(mut rows) => rows.pop(),
        Err(error) => return (None, Some(error.0)),
    };
    let key = format!(
        "card:{}:{}:{}:{}",
        task.id,
        task.updated_at,
        latest.as_ref().map(|row| row.log_id).unwrap_or(0),
        effective.token
    );
    if let Some(cached) = view_cache_get(&key) {
        return (Some(cached), None);
    }
    let opts = render_opts();
    let mut items = match latest {
        Some(row) => jitter_core::view::resolve_card(
            &effective.template,
            Some(&row.into_sample()),
            &opts,
        ),
        None => Vec::new(),
    };
    if let Some(wanted) = selected_card_fields(task) {
        let picked: Vec<_> = wanted
            .iter()
            .filter_map(|label| items.iter().find(|item| &item.label == label).cloned())
            .collect();
        if !picked.is_empty() {
            items = picked;
        }
    }
    items.truncate(3);
    let value = serde_json::to_value(&items).unwrap_or(Json::Null);
    view_cache_put(key, value.clone());
    (Some(value), None)
}

fn sample_json(sample: Option<&jitter_core::view::Sample>) -> Json {
    match sample {
        Some(sample) => json!({
            "logId": sample.log_id,
            "executedAt": sample.executed_at,
            "status": sample.status,
            "durationMs": sample.duration_ms,
            "ok": true,
        }),
        None => Json::Null,
    }
}

fn view_payload(
    effective: &EffectiveTemplate,
    view: &jitter_core::view::ResolvedView,
    sample: Option<&jitter_core::view::Sample>,
    stale: bool,
) -> Json {
    let mut warnings = effective.warnings.clone();
    warnings.extend(view.warnings.iter().cloned());
    json!({
        "enabled": true,
        "template": {
            "id": effective.id,
            "name": effective.name,
            "builtin": effective.builtin,
        },
        "sample": sample_json(sample),
        "card": view.card,
        "blocks": view.blocks,
        "warnings": warnings,
        "stale": stale || view.stale,
    })
}

/// 载入看板需要的数据：当前样本、上一次样本、趋势点、是否已经过期。
fn load_view_data(
    task_id: &str,
    template: &jitter_core::view::ViewTemplate,
) -> Result<
    (
        Option<jitter_core::view::Sample>,
        Option<jitter_core::view::Sample>,
        Vec<(i64, f64)>,
        bool,
    ),
    String,
> {
    let trend_request = template.trend_request().map(|(path, format, scale, limit)| {
        (path.to_string(), format.to_string(), scale.map(str::to_string), limit)
    });
    let limit = trend_request
        .as_ref()
        .map(|(_, _, _, limit)| *limit)
        .unwrap_or_else(|| if template.needs_history() { 2 } else { 1 });
    let rows = db::success_log_samples(task_id, limit as i64).map_err(|error| error.0)?;
    let sample = rows.first().map(|row| row.clone().into_sample());
    let previous = rows.get(1).map(|row| row.clone().into_sample());

    let mut trend: Vec<(i64, f64)> = Vec::new();
    if let Some((path, format, scale, _)) = trend_request {
        for row in &rows {
            let Some(body) = row.body.as_deref() else {
                continue;
            };
            if let Some(value) = jitter_core::view::numeric_at(body, &path, &format, scale.as_deref()) {
                trend.push((row.executed_at, value));
            }
        }
    }

    let stale = match (db::get_last_task_log(task_id).ok().flatten(), sample.as_ref()) {
        (Some(last), Some(sample)) => last.id != sample.log_id,
        (Some(_), None) => true,
        _ => false,
    };
    Ok((sample, previous, trend, stale))
}

async fn get_task_view(
    Path(id): Path<String>,
    Query(_params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    match db::blocking(move || {
        guard_view(Ok(Some(empty_view_payload())), || {
        let Some(task) = db::get_task(&id)? else {
            return Ok(None);
        };
        if task.view_enabled == 0 {
            return Ok(Some(json!({ "enabled": false })));
        }
        let effective = load_effective_template(&task).map_err(db::DbError)?;
        let (sample, previous, trend, stale) =
            load_view_data(&task.id, &effective.template).map_err(db::DbError)?;
        let opts = render_opts();
        let view = jitter_core::view::resolve(
            &effective.template,
            sample.as_ref(),
            previous.as_ref(),
            &trend,
            &opts,
        );
        let mut payload = view_payload(&effective, &view, sample.as_ref(), stale);
        // 任务里勾选的卡片指标在详情里也按同样的顺序排。
        if let Some(wanted) = selected_card_fields(&task) {
            if let Some(card) = payload.get_mut("card").and_then(|value| value.as_array_mut()) {
                card.sort_by_key(|item| {
                    let label = item.get("label").and_then(Json::as_str).unwrap_or("");
                    wanted
                        .iter()
                        .position(|candidate| candidate == label)
                        .unwrap_or(usize::MAX)
                });
            }
        }
        Ok(Some(payload))
        })
    })
    .await
    {
        Ok(Some(payload)) => AxumJson(payload).into_response(),
        Ok(None) => not_found(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn preview_task_view(Path(id): Path<String>, AxumJson(body): AxumJson<Json>) -> Response {
    let template_raw = body
        .get("template")
        .and_then(Json::as_str)
        .map(str::to_string);
    let template_id = body
        .get("templateId")
        .and_then(Json::as_str)
        .map(str::to_string);
    let log_id = body.get("logId").and_then(Json::as_i64);
    match db::blocking(move || {
        guard_view(Ok(Some(Ok(empty_view_payload()))), || {
        let Some(task) = db::get_task(&id)? else {
            return Ok(None);
        };
        // 1) 模板来源：内联 JSON → 模板库 → 任务当前生效的模板。
        let effective = if let Some(raw) = template_raw {
            match jitter_core::view::parse_template(&raw) {
                Ok((template, issues)) => EffectiveTemplate {
                    template,
                    id: None,
                    name: Some("预览".to_string()),
                    builtin: false,
                    token: "preview".to_string(),
                    warnings: issue_messages(&issues),
                },
                Err(issues) => return Ok(Some(Err(issues))),
            }
        } else if let Some(template_id) = template_id {
            let Some(row) = db::get_view_template(&template_id)? else {
                return Ok(Some(Err(vec![jitter_core::view::TemplateIssue {
                    path: "templateId".to_string(),
                    message: "模板不存在".to_string(),
                    level: jitter_core::view::IssueLevel::Error,
                }])));
            };
            match jitter_core::view::parse_template(&row.template) {
                Ok((template, issues)) => EffectiveTemplate {
                    template,
                    id: Some(row.id.clone()),
                    name: Some(row.name.clone()),
                    builtin: row.builtin == 1,
                    token: format!("{}:{}", row.id, row.updated_at),
                    warnings: issue_messages(&issues),
                },
                Err(issues) => return Ok(Some(Err(issues))),
            }
        } else {
            match load_effective_template(&task) {
                Ok(effective) => effective,
                Err(message) => {
                    return Ok(Some(Err(vec![jitter_core::view::TemplateIssue {
                        path: "template".to_string(),
                        message,
                        level: jitter_core::view::IssueLevel::Error,
                    }])))
                }
            }
        };

        // 2) 样本来源：指定日志 → 最近一次成功。
        let sample = match log_id {
            Some(log_id) => db::view_sample_for_log(log_id)?.map(|row| row.into_sample()),
            None => db::success_log_samples(&task.id, 1)?
                .first()
                .map(|row| row.clone().into_sample()),
        };
        let opts = render_opts();
        let view = jitter_core::view::resolve(&effective.template, sample.as_ref(), None, &[], &opts);
        Ok(Some(Ok(view_payload(
            &effective,
            &view,
            sample.as_ref(),
            false,
        ))))
        })
    })
    .await
    {
        Ok(Some(Ok(payload))) => AxumJson(payload).into_response(),
        Ok(Some(Err(issues))) => {
            let messages: Vec<String> = issue_messages(&issues);
            (
                StatusCode::BAD_REQUEST,
                AxumJson(json!({ "error": "模板有问题", "issues": messages })),
            )
                .into_response()
        }
        Ok(None) => not_found(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

// ---- 模板库 ----

fn template_row_json(row: &db::ViewTemplateRow, task_count: i64) -> Json {
    let issue = jitter_core::view::parse_template(&row.template)
        .err()
        .map(|issues| issue_messages(&issues).join("；"));
    json!({
        "id": row.id,
        "name": row.name,
        "description": row.description,
        "builtin": row.builtin == 1,
        "updatedAt": row.updated_at,
        "taskCount": task_count,
        "template": row.template,
        "issue": issue,
    })
}

fn templates_payload() -> Result<Json, db::DbError> {
    guard_view(Ok(json!({ "templates": [] })), templates_payload_inner)
}

fn templates_payload_inner() -> Result<Json, db::DbError> {
    let rows = db::list_view_templates()?;
    let templates: Vec<Json> = rows
        .iter()
        .map(|row| {
            let count = db::count_tasks_using_template(&row.id).unwrap_or(0);
            template_row_json(row, count)
        })
        .collect();
    Ok(json!({ "templates": templates }))
}

async fn list_view_templates_route() -> Response {
    match db::blocking(templates_payload).await {
        Ok(payload) => AxumJson(payload).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

fn parse_template_body(body: &Json) -> Result<(String, Option<String>, String), Response> {
    let name = body
        .get("name")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| bad_request("请填写模板名称"))?;
    if name.chars().count() > 60 {
        return Err(bad_request("模板名称不能超过 60 个字符"));
    }
    let description = body
        .get("description")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let raw = body
        .get("template")
        .and_then(Json::as_str)
        .map(str::to_string)
        .ok_or_else(|| bad_request("缺少 template"))?;
    if let Err(issues) = jitter_core::view::parse_template(&raw) {
        return Err((
            StatusCode::BAD_REQUEST,
            AxumJson(json!({
                "error": "模板有问题",
                "issues": issue_messages(&issues),
            })),
        )
            .into_response());
    }
    Ok((name, description, raw))
}

async fn create_view_template(AxumJson(body): AxumJson<Json>) -> Response {
    let (name, description, raw) = match parse_template_body(&body) {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let now = executor::now_ms();
    let row = db::ViewTemplateRow {
        id: uuid(),
        name,
        description,
        builtin: 0,
        template: raw,
        created_at: now,
        updated_at: now,
    };
    let id = row.id.clone();
    match db::blocking(move || {
        db::upsert_view_template(&row)?;
        templates_payload()
    })
    .await
    {
        Ok(payload) => {
            let mut payload = payload;
            payload["createdId"] = Json::String(id);
            AxumJson(payload).into_response()
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn update_view_template(Path(id): Path<String>, AxumJson(body): AxumJson<Json>) -> Response {
    let (name, description, raw) = match parse_template_body(&body) {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let now = executor::now_ms();
    match db::blocking(move || {
        let Some(existing) = db::get_view_template(&id)? else {
            return Ok(None);
        };
        if existing.builtin == 1 {
            return Ok(Some(Err("内置模板不能直接修改，请「另存为」后再改")));
        }
        db::upsert_view_template(&db::ViewTemplateRow {
            id: id.clone(),
            name,
            description,
            builtin: 0,
            template: raw,
            created_at: existing.created_at,
            updated_at: now,
        })?;
        Ok(Some(Ok(templates_payload()?)))
    })
    .await
    {
        Ok(Some(Ok(payload))) => AxumJson(payload).into_response(),
        Ok(Some(Err(message))) => bad_request(message),
        Ok(None) => not_found(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn delete_view_template(Path(id): Path<String>) -> Response {
    match db::blocking(move || {
        let Some(existing) = db::get_view_template(&id)? else {
            return Ok(None);
        };
        if existing.builtin == 1 {
            return Ok(Some(Err("内置模板不能删除")));
        }
        let affected = db::task_names_using_template(&id)?;
        let deleted = db::delete_view_template(&id)?;
        Ok(Some(Ok((deleted, affected))))
    })
    .await
    {
        Ok(Some(Ok((deleted, affected)))) => {
            AxumJson(json!({ "deleted": deleted, "affectedTasks": affected })).into_response()
        }
        Ok(Some(Err(message))) => bad_request(message),
        Ok(None) => not_found(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn duplicate_view_template(Path(id): Path<String>) -> Response {
    let now = executor::now_ms();
    match db::blocking(move || {
        let Some(existing) = db::get_view_template(&id)? else {
            return Ok(None);
        };
        let copied = db::ViewTemplateRow {
            id: uuid(),
            name: format!("{} - 副本", existing.name),
            description: existing.description.clone(),
            builtin: 0,
            template: existing.template.clone(),
            created_at: now,
            updated_at: now,
        };
        // 内置模板另存为时，顺手把名字里的「副本」去掉更自然。
        let copied = if existing.builtin == 1 {
            db::ViewTemplateRow {
                name: existing.name.clone(),
                ..copied
            }
        } else {
            copied
        };
        let created_id = copied.id.clone();
        db::upsert_view_template(&copied)?;
        Ok(Some((created_id, templates_payload()?)))
    })
    .await
    {
        Ok(Some((created_id, mut payload))) => {
            payload["createdId"] = Json::String(created_id);
            AxumJson(payload).into_response()
        }
        Ok(None) => not_found(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn reset_builtin_template(Path(id): Path<String>) -> Response {
    match db::blocking(move || {
        let reset = db::reset_builtin_view_template(&id)?;
        Ok((reset, templates_payload()?))
    })
    .await
    {
        Ok((false, _)) => bad_request("只能恢复内置模板"),
        Ok((true, payload)) => AxumJson(payload).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn infer_view_template(AxumJson(body): AxumJson<Json>) -> Response {
    let Some(log_id) = body.get("logId").and_then(Json::as_i64) else {
        return bad_request("缺少 logId");
    };
    match db::blocking(move || {
        let Some(sample) = db::view_sample_for_log(log_id)? else {
            return Ok(None);
        };
        let Some(raw) = sample.body.as_deref() else {
            return Ok(Some(Err("该日志没有可用正文".to_string())));
        };
        match jitter_core::view::infer_template(raw) {
            Some(template) => Ok(Some(Ok(template))),
            None => Ok(Some(Err("响应不是 JSON，无法自动推断".to_string()))),
        }
    })
    .await
    {
        Ok(Some(Ok(template))) => AxumJson(json!({ "template": template })).into_response(),
        Ok(Some(Err(message))) => bad_request(message),
        Ok(None) => not_found(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

/// 保存任务前把模板内容落到任务里。
///
/// 优先用客户端直接填的 JSON（任务自带模板，不再依赖模板库）；
/// 只有「引用模板库」时才按 id 查一份快照存进任务。
async fn attach_view_snapshot(input: &mut db::NewTaskInput) {
    if !input.view_enabled {
        input.view_template = None;
        input.view_template_id = None;
        return;
    }
    if input.view_template.is_some() {
        return;
    }
    let Some(template_id) = input.view_template_id.clone() else {
        return;
    };
    if let Ok(Some(row)) = db::blocking(move || db::get_view_template(&template_id)).await {
        input.view_template = Some(row.template);
    }
}

async fn create_task(AxumJson(body): AxumJson<Json>) -> Response {
    let mut input = match parse_task_input(&body) {
        Ok(input) => input,
        Err(error) => {
            return match error.field {
                Some(field) => bad_request_with_field(error.message, field),
                None => bad_request(error.message),
            }
        }
    };
    attach_view_snapshot(&mut input).await;
    let id = uuid();
    // 插入与排期收尾放进独立转换任务：请求被取消，已落库的任务仍会被排期，
    // 恢复门读许可同样由转换任务持有，restore 不会插进「写入后、排期前」的空档。
    task_transition(id.clone(), move || async move {
        let schedule_id = id.clone();
        let create_id = id.clone();
        // 写入与首次视图读放在同一个闭包；排期（`schedule_new_task`）写回后再重读一次，
        // 响应返回的是调度器写回后的当前 DB 版本。
        let view = match db::blocking(move || {
            let task = db::create_task(&input, &create_id, executor::now_ms())?;
            Ok(task_view(&task))
        })
        .await
        {
            Ok(view) => view,
            Err(error) => return bad_request(error.0),
        };
        #[cfg(test)]
        crate::api::tests::lifecycle_test_gate().await;
        scheduler::schedule_new_task(&schedule_id).await;
        // 排期写回后重读，响应的 updated_at/next_run_at 必须等于 DB 当前值（B3）。
        let view = task_view_after_schedule(&schedule_id, view).await;
        (StatusCode::CREATED, AxumJson(json!({ "task": view }))).into_response()
    })
    .await
}

async fn get_task(Path(id): Path<String>) -> Response {
    match read_task(id).await {
        Ok(Some(task)) => task_view_response(task).await,
        Ok(None) => not_found(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

/// 关停前等待所有已登记的独立转换任务收尾（restore 换库、排期写入都不被打断）。
/// 每个转换只包含有界数据库操作；必须等它们释放恢复门后才能继续关停。
pub async fn drain_task_transitions() {
    let mut pending = {
        let mut registry = PENDING_TRANSITIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry.draining = true;
        std::mem::take(&mut registry.pending)
    };
    pending.retain(|entry| !entry.is_finished());
    for handle in pending {
        handle.await.expect("任务状态转换任务异常退出");
    }
}

#[cfg(test)]
fn reopen_task_transitions_for_tests() {
    let mut registry = PENDING_TRANSITIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry.draining = false;
    registry.pending.clear();
}

/// 状态转换的统一入口：真正的转换跑在独立登记的任务里。
///
/// 恢复门的读许可与准入守卫都在转换任务内部获取并持有到「写库 + 排期收尾」
/// 完成：请求 future 被取消不会释放它们，restore 必须等转换结束才能关库换库，
/// 排期收尾也不会因 scheduler::stop 清空准入而失去保护。
async fn task_transition<F, Fut>(task_id: String, operation: F) -> Response
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Response> + Send + 'static,
{
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    {
        let mut registry = PENDING_TRANSITIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if registry.draining {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Jitter 正在关闭，不能再修改任务",
            );
        }
        let handle = tokio::spawn(async move {
            let response = {
                let _restore_permit = RESTORE_GATE.read().await;
                let _transition = scheduler::TaskTransitionGuard::new(&task_id);
                operation().await
            };
            // 先释放两把锁再交接响应：调用方看到「完成」时读许可一定已经放开。
            let _ = done_tx.send(response);
        });
        registry.pending.retain(|entry| !entry.is_finished());
        registry.pending.push(handle);
    };
    match done_rx.await {
        Ok(response) => response,
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("任务状态转换任务异常退出：{error}"),
        ),
    }
}

async fn update_task(Path(id): Path<String>, AxumJson(body): AxumJson<Json>) -> Response {
    let mut input = match parse_task_input(&body) {
        Ok(input) => input,
        Err(error) => {
            return match error.field {
                Some(field) => bad_request_with_field(error.message, field),
                None => bad_request(error.message),
            }
        }
    };
    attach_view_snapshot(&mut input).await;
    // 可选乐观锁：客户端先 GET 比较，再带 expected_updated_at 提交；不传保持旧行为。
    let expected_updated_at = match body.get("expected_updated_at") {
        None | Some(Json::Null) => None,
        Some(value) => match value.as_i64() {
            Some(timestamp) => Some(timestamp),
            None => {
                return workspace_bad_request(
                    "INVALID_EXPECTED_UPDATED_AT",
                    "expected_updated_at 必须是数字（任务 updated_at）",
                    Some("expected_updated_at"),
                )
            }
        },
    };
    task_transition(id.clone(), move || async move {
        let transition_id = id.clone();
        let outcome = db::blocking(move || {
            Ok(
                match db::update_task_config_checked(
                    &id,
                    &input,
                    executor::now_ms(),
                    expected_updated_at,
                )? {
                    db::TaskUpdateOutcome::Updated(task) => {
                        TaskUpdateResult::Updated(task_view(&task))
                    }
                    db::TaskUpdateOutcome::NotFound => TaskUpdateResult::NotFound,
                    db::TaskUpdateOutcome::VersionConflict(task) => {
                        TaskUpdateResult::Conflict(task_view(&task))
                    }
                },
            )
        })
        .await;
        #[cfg(test)]
        crate::api::tests::lifecycle_test_gate().await;
        match outcome {
            Ok(TaskUpdateResult::Updated(view)) => {
                scheduler::schedule_new_task(&transition_id).await;
                // 排期写回后重读，避免响应返回排期前的旧 updated_at（B3）。
                let view = task_view_after_schedule(&transition_id, view).await;
                AxumJson(json!({ "task": view })).into_response()
            }
            Ok(TaskUpdateResult::NotFound) => not_found(),
            Ok(TaskUpdateResult::Conflict(current)) => (
                StatusCode::CONFLICT,
                AxumJson(json!({
                    "code": "TASK_VERSION_CONFLICT",
                    "error": "任务已被其他操作修改，请重新比较后再同步",
                    "current": current,
                })),
            )
                .into_response(),
            Err(error) => {
                scheduler::schedule_new_task(&transition_id).await;
                bad_request(error.0)
            }
        }
    })
    .await
}

async fn delete_task(Path(id): Path<String>) -> Response {
    task_transition(id.clone(), move || async move {
        let transition_id = id.clone();
        #[cfg(test)]
        crate::api::tests::lifecycle_test_gate().await;
        match db::blocking(move || db::delete_task(&id)).await {
            Ok(outcome) if outcome.deleted => {
                scheduler::cancel_task(&transition_id);
                AxumJson(json!({
                    "ok": true,
                    "id": transition_id,
                    "deleted_logs": outcome.deleted_logs,
                    "deleted_test_runs": outcome.deleted_test_runs,
                }))
                .into_response()
            }
            Ok(_) => not_found(),
            Err(error) => {
                scheduler::schedule_new_task(&transition_id).await;
                error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0)
            }
        }
    })
    .await
}

async fn stop_task(Path(id): Path<String>) -> Response {
    let task = match read_task(id.clone()).await {
        Ok(Some(task)) => task,
        Ok(None) => return not_found(),
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    };
    if task.status != "active" {
        return task_view_response(task).await;
    }
    task_transition(id.clone(), move || async move {
        let transition_id = id.clone();
        #[cfg(test)]
        crate::api::tests::lifecycle_test_gate().await;
        let fallback = task.clone();
        // 改状态、清暂停区间、回读并成图放在同一个闭包：
        // 准入锁（`block_task_runs`）在这些写入收尾前不会放开，旧实现同样不允许插入。
        let stopped = db::blocking(move || {
            // TS 版停止时一并清掉暂停区间：单条 UPDATE 保证不会只改一半。
            db::update_task_status_and_clear_pause(
                &id,
                jitter_core::types::TaskStatus::Stopped,
                None,
                executor::now_ms(),
            )?;
            let task = db::get_task(&id).ok().flatten().unwrap_or(fallback);
            Ok(task_view(&task))
        })
        .await;
        match stopped {
            Ok(view) => AxumJson(json!({ "task": view })).into_response(),
            Err(error) => {
                scheduler::schedule_new_task(&transition_id).await;
                error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0)
            }
        }
    })
    .await
}

async fn start_task(Path(id): Path<String>) -> Response {
    // 与 update/delete/stop 同一套独立转换收尾：active 提交后即使请求被取消，
    // 排期（schedule_new_task）与恢复门读许可仍由转换任务持有到收尾完成。
    task_transition(id.clone(), move || async move {
        let schedule_id = id.clone();
        let view_id = id.clone();
        let read_id = id.clone();
        let task = match db::blocking(move || db::get_task(&read_id)).await {
            Ok(Some(task)) => task,
            Ok(None) => return not_found(),
            Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
        };
        if task.status != "stopped" {
            return task_view_response(task).await;
        }
        let fallback = task.clone();
        let status_id = id;
        // 与 TS 版一致：恢复 = 状态回 active + 清暂停区间。
        if let Err(error) = db::blocking(move || {
            db::update_task_status_and_clear_pause(
                &status_id,
                jitter_core::types::TaskStatus::Active,
                None,
                executor::now_ms(),
            )?;
            Ok(())
        })
        .await
        {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0);
        }
        #[cfg(test)]
        crate::api::tests::lifecycle_test_gate().await;
        scheduler::schedule_new_task(&schedule_id).await;
        // 回读放在排期之后：旧实现在这里重新取行，响应里带的是刚排好的下次执行时刻。
        match db::blocking(move || {
            let task = db::get_task(&view_id).ok().flatten().unwrap_or(fallback);
            Ok(task_view(&task))
        })
        .await
        {
            Ok(view) => AxumJson(json!({ "task": view })).into_response(),
            Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
        }
    })
    .await
}

async fn run_task(Path(id): Path<String>) -> Response {
    let (run, task) = match scheduler::begin_task_run(
        &id,
        tokio_util::sync::CancellationToken::new(),
        scheduler::RunAdmission::Manual,
    )
    .await
    {
        scheduler::RunAdmissionResult::Admitted(run, task) => (run, task),
        scheduler::RunAdmissionResult::Missing => return not_found(),
        scheduler::RunAdmissionResult::Busy => return conflict("任务正在执行中，请等它结束再试"),
        scheduler::RunAdmissionResult::DatabaseError(error) => {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0)
        }
        _ => return conflict("任务正在更新或停止，请稍后再试"),
    };
    // 与 TS 版一致：同步执行，返回完整结果（页面显示判定与耗时）。
    let outcome =
        executor::execute_task_run(&task, &run.cancel, jitter_core::types::RunSource::Manual).await;
    drop(run);
    run_response(outcome)
}

fn run_response(outcome: executor::RunOutcome) -> Response {
    AxumJson(json!({
        "ok": true,
        "status": outcome.status,
        "matched": outcome.matched,
        "skipped": outcome.skipped,
        "error": outcome.error,
        "aborted": outcome.aborted,
        "durationMs": outcome.duration_ms,
        "notifySent": outcome.notify_sent,
        "notifyStatus": outcome.notify_status,
        "notifyError": outcome.notify_error,
    }))
    .into_response()
}

/// 回读任务并成图：读库失败按旧语义退回手上那一行（不改成错误响应）。
async fn refresh_task_view(id: String, fallback: db::TaskRow) -> Response {
    match db::blocking(move || {
        let task = db::get_task(&id).ok().flatten().unwrap_or(fallback);
        Ok(task_view(&task))
    })
    .await
    {
        Ok(view) => AxumJson(json!({ "task": view })).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn pause_task(Path(id): Path<String>, AxumJson(body): AxumJson<Json>) -> Response {
    let days = body
        .get("days")
        .and_then(|value| value.as_i64())
        .unwrap_or(1);
    let starts_today = body
        .get("starts_today")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if !(1..=jitter_core::window::MAX_PAUSE_DAYS).contains(&days) {
        return bad_request(format!(
            "暂停天数必须是 1–{} 天",
            jitter_core::window::MAX_PAUSE_DAYS
        ));
    }
    let now = executor::now_ms();
    let pause = jitter_core::window::pause_interval(now, days, starts_today);
    let task = match read_task(id.clone()).await {
        Ok(Some(task)) => task,
        Ok(None) => return not_found(),
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    };
    if task.status != "active" {
        return bad_request("任务已停止，无法暂停；请先恢复任务");
    }
    let stored = StoredSchedule {
        schedule_kind: Some(task.schedule_kind.clone()),
        window_start: Some(task.window_start.clone()),
        window_end: Some(task.window_end.clone()),
        daily_jitter_minutes: Some(task.daily_jitter_minutes),
        interval_seconds: task.interval_seconds,
        interval_jitter_seconds: Some(task.interval_jitter_seconds),
        interval_start_at: task.interval_start_at,
    };
    let spec = match schedule_of(&stored) {
        Ok(spec) => spec,
        Err(error) => return bad_request(error.0),
    };
    // 暂停从明天开始时，今天的计划必须保留；其它情况从暂停结束后的
    // 第一个可执行时刻重新规划。计划算出之后再改库/动定时器，避免失败后任务停摆。
    let next = match task.next_run_at {
        Some(existing) if existing < pause.from || existing >= pause.until => existing,
        _ => match jitter_core::schedule::plan_schedule_new(
            now,
            &spec,
            Some(pause),
            &mut rand_thread(),
        ) {
            Ok(next) => next,
            Err(error) => return bad_request(error.0),
        },
    };
    let resume_id = id.clone();
    let (pause_from, pause_until) = (pause.from, pause.until);
    let fallback = task.clone();
    // 暂停区间落库与回读成图放同一个闭包：中间不会有别的写入插进来。
    // 写库失败直接返回，定时器保持原状。
    let paused = db::blocking(move || {
        db::set_task_pause(&id, Some((pause_from, pause_until)), Some(next), now)?;
        let task = db::get_task(&id).ok().flatten().unwrap_or(fallback);
        Ok(task_view(&task))
    })
    .await;
    match paused {
        Ok(view) => {
            scheduler::cancel_schedule(&resume_id);
            scheduler::schedule_resume(&resume_id, next).await;
            AxumJson(json!({ "task": view })).into_response()
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

/// 取消暂停（active）或恢复一个已停止的任务（与 TS 版 resumeTask 对齐）。
async fn resume_task(Path(id): Path<String>) -> Response {
    let Some(task) = read_task(id.clone()).await.ok().flatten() else {
        return not_found();
    };
    let now = executor::now_ms();

    if task.status == "active" {
        let has_pause = task.paused_from.is_some() || task.paused_until.is_some();
        if has_pause {
            // 取消暂停立即恢复调度，即使在窗口中途。
            let stored = StoredSchedule {
                schedule_kind: Some(task.schedule_kind.clone()),
                window_start: Some(task.window_start.clone()),
                window_end: Some(task.window_end.clone()),
                daily_jitter_minutes: Some(task.daily_jitter_minutes),
                interval_seconds: task.interval_seconds,
                interval_jitter_seconds: Some(task.interval_jitter_seconds),
                interval_start_at: task.interval_start_at,
            };
            let Ok(spec) = schedule_of(&stored) else {
                return bad_request("任务调度配置无效");
            };
            match jitter_core::schedule::plan_schedule_new(now, &spec, None, &mut rand_thread()) {
                Ok(target) => {
                    let resume_id = id.clone();
                    let fallback = task.clone();
                    let cleared = db::blocking(move || {
                        db::set_task_pause(&id, None, Some(target), now)?;
                        let task = db::get_task(&id).ok().flatten().unwrap_or(fallback);
                        Ok(task_view(&task))
                    })
                    .await;
                    match cleared {
                        Ok(view) => {
                            scheduler::cancel_schedule(&resume_id);
                            scheduler::schedule_resume(&resume_id, target).await;
                            return AxumJson(json!({ "task": view })).into_response();
                        }
                        Err(error) => {
                            return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0)
                        }
                    }
                }
                Err(_) => return bad_request("无法重新计算下一次执行"),
            }
        } else if task.next_run_at.is_none() {
            // 修复丢了计划的 active 任务。
            scheduler::schedule_new_task(&id).await;
        }
        return refresh_task_view(id, task).await;
    }

    // stopped → active：恢复调度。
    let write_id = id.clone();
    if let Err(error) = db::blocking(move || {
        db::update_task_status_and_clear_pause(
            &write_id,
            jitter_core::types::TaskStatus::Active,
            None,
            now,
        )?;
        Ok(())
    })
    .await
    {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0);
    }
    scheduler::schedule_new_task(&id).await;
    refresh_task_view(id, task).await
}

async fn reorder_tasks(AxumJson(body): AxumJson<Json>) -> Response {
    let Some(ids) = body.get("ids").and_then(|value| value.as_array()) else {
        return bad_request("ids 必须是任务 id 组成的数组");
    };
    let ids: Vec<String> = ids
        .iter()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect();
    // 读列表 → 校验 → 写入 → 回读成图：一次串行闭包，保持「校验的就是改的」这个旧顺序。
    // 读列表失败沿用旧语义（当成空表 → 校验不过 → 409）。
    let payload = db::blocking(move || {
        let existing: Vec<String> = db::list_tasks()
            .unwrap_or_default()
            .into_iter()
            .map(|task| task.id)
            .collect();
        let known: std::collections::HashSet<&String> = existing.iter().collect();
        let unique: std::collections::HashSet<&String> = ids.iter().collect();
        if ids.len() != existing.len()
            || unique.len() != ids.len()
            || ids.iter().any(|id| !known.contains(id))
        {
            return Ok(None);
        }
        db::reorder_tasks(&ids)?;
        let tasks = db::list_tasks().unwrap_or_default();
        Ok(Some(tasks.iter().map(task_view).collect::<Vec<_>>()))
    })
    .await;
    match payload {
        Ok(Some(views)) => AxumJson(json!({ "ok": true, "tasks": views })).into_response(),
        Ok(None) => conflict("任务列表已变化，请刷新后重试"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

fn parse_log_minute_param(
    params: &std::collections::HashMap<String, String>,
    key: &str,
) -> Result<Option<i64>, String> {
    let Some(raw) = params.get(key).map(|value| value.trim()).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let value = raw
        .parse::<i64>()
        .map_err(|_| format!("{key} 必须是毫秒时间戳"))?;
    if value < 0 {
        return Err(format!("{key} 不能是负数"));
    }
    Ok(Some(value - value % 60_000))
}

async fn list_logs(
    Path(id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(task) = read_task(id.clone()).await.ok().flatten() else {
        return not_found();
    };
    let config = get_active_config();

    // 结果口径筛选：过滤发生在 SQL 层，所以「只看成功」拿到的是成功记录本身，
    // 不会被大量跳过记录挤到列表后面去。
    let outcome = match params.get("outcome") {
        Some(raw) => match db::LogOutcome::parse(raw) {
            Some(outcome) => outcome,
            None => return bad_request("outcome 只能是 all / success / failed / skipped"),
        },
        None => db::LogOutcome::All,
    };
    let from = match parse_log_minute_param(&params, "from") {
        Ok(from) => from,
        Err(message) => return bad_request(message),
    };
    let to_minute = match parse_log_minute_param(&params, "to") {
        Ok(to) => to,
        Err(message) => return bad_request(message),
    };
    let until = match to_minute {
        Some(minute) => match minute.checked_add(60_000) {
            Some(until) => Some(until),
            None => return bad_request("to 时间戳过大"),
        },
        None => None,
    };
    if let (Some(from), Some(to)) = (from, to_minute) {
        if from > to {
            return bad_request("from 不能晚于 to");
        }
    }
    let time_filtered = from.is_some() || until.is_some();
    let filtered = outcome != db::LogOutcome::All || time_filtered;

    // 时间范围检索按页返回，前端自动翻页查全；单页有界，避免长时间占用数据库闸门。
    let limit = if time_filtered {
        params
            .get("limit")
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(TIME_RANGE_LOG_PAGE_SIZE)
            .clamp(1, TIME_RANGE_LOG_PAGE_SIZE)
    } else if filtered {
        params
            .get("limit")
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(FILTERED_LOG_LIMIT)
            .clamp(1, FILTERED_LOG_LIMIT)
    } else {
        params
            .get("limit")
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(config.logs_page_size)
            .clamp(1, config.logs_max_page_size.max(1))
    };

    // 游标 "<executed_at>:<id>"（与 TS 版一致，坏格式直接 400）。
    let mut before: Option<db::LogCursor> = None;
    if let Some(raw) = params.get("before").filter(|value| !value.is_empty()) {
        let parts: Vec<&str> = raw.split(':').collect();
        if parts.len() != 2 {
            return bad_request("before 必须是 <executed_at>:<id> 形式的游标");
        }
        let (at, log_id) = (parts[0].parse::<i64>(), parts[1].parse::<i64>());
        match (at, log_id) {
            (Ok(executed_at), Ok(log_id)) if executed_at >= 0 && log_id > 0 => {
                before = Some(db::LogCursor {
                    executed_at,
                    id: log_id,
                });
            }
            _ => return bad_request("before 必须是 <executed_at>:<id> 形式的游标"),
        }
    }

    // 保留窗口之外的日志不查询、不渲染。
    // 窗口按任务算：任务单独设置过天数就用它自己的，否则用全局的。
    // 保留窗口 → 取页 → 并入通知 → 计数：整段读放在同一个闭包里，
    // 一次读到的就是同一时刻的口径（旧实现里这几步之间也不会插入别的写入）。
    let default_retention = config.log_retention_days;
    let task_retention = task.log_retention_days;
    let payload = db::blocking(move || {
        let global_retention =
            db::get_effective_retention_days(default_retention).unwrap_or(default_retention);
        let retention_days = task_retention.unwrap_or(global_retention);
        let since = if time_filtered {
            from
        } else if retention_days > 0 {
            Some(executor::now_ms() - retention_days * 24 * 60 * 60 * 1000)
        } else {
            None
        };
        let mut rows = if time_filtered {
            db::list_log_summaries_between(&id, limit + 1, before, since, until, outcome)?
        } else {
            db::list_log_summaries(&id, limit + 1, before, since, outcome)?
        };
        let has_more = rows.len() > limit as usize;
        if has_more {
            rows.truncate(limit as usize);
        }
        // 通知是任务执行的附属数据：并入父行返回，不再单独成行。
        let parent_ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
        let notify_rows = db::list_notify_summaries(&parent_ids).unwrap_or_default();
        let mut notify_by_parent: std::collections::HashMap<i64, db::LogSummary> =
            std::collections::HashMap::new();
        for notify in notify_rows {
            let replace = match notify_by_parent.get(&notify.parent_log_id.unwrap_or(0)) {
                None => true,
                Some(current) => {
                    (notify.executed_at, notify.id) > (current.executed_at, current.id)
                }
            };
            if replace {
                if let Some(parent_id) = notify.parent_log_id {
                    notify_by_parent.insert(parent_id, notify);
                }
            }
        }
        let logs: Vec<Json> = rows
            .iter()
            .map(|row| {
                let mut value = serde_json::to_value(row).unwrap_or(Json::Null);
                if let Some(object) = value.as_object_mut() {
                    if let Some(notify) = notify_by_parent.get(&row.id) {
                        object.insert(
                            "notify".into(),
                            serde_json::to_value(notify).unwrap_or(Json::Null),
                        );
                    }
                }
                value
            })
            .collect();
        // 筛选模式下回报匹配总数：用户要知道「共 N 条」，
        // 才知道看到的这些是不是全部。
        let matched_total = if filtered && (!time_filtered || before.is_none()) {
            if time_filtered {
                db::count_log_summaries_between(&id, since, until, outcome).unwrap_or(0)
            } else {
                db::count_log_summaries(&id, since, outcome).unwrap_or(0)
            }
        } else {
            0
        };
        Ok(json!({
            "logs": logs,
            "has_more": has_more,
            "retention_days": retention_days,
            "outcome": outcome.as_str(),
            "matched_total": matched_total,
        }))
    })
    .await;
    match payload {
        Ok(body) => AxumJson(body).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn get_log_detail(Path(id): Path<String>) -> Response {
    let Ok(log_id) = id.parse::<i64>() else {
        return bad_request("日志 id 必须是数字");
    };
    match db::blocking(move || {
        Ok(match db::get_log(log_id)? {
            Some(log) => {
                // 通知随它的执行详情一起返回；通知行本身不附带。
                let mut value = serde_json::to_value(&log).unwrap_or(Json::Null);
                if log.kind != "notify" {
                    if let Ok(Some(notify)) = db::get_notify_by_parent(log.id) {
                        if let Some(object) = value.as_object_mut() {
                            object.insert(
                                "notify".into(),
                                serde_json::to_value(&notify).unwrap_or(Json::Null),
                            );
                        }
                    }
                }
                Some(value)
            }
            None => None,
        })
    })
    .await
    {
        Ok(Some(value)) => AxumJson(json!({ "log": value })).into_response(),
        Ok(None) => not_found(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn metrics() -> Response {
    // 与 TS 版一致：报告对象直接作为响应体（页面读 data.overview）。
    // 在跑的报告数取自调度器内存表，先算好再进闭包，避免在阻塞线程里碰调度锁。
    let running = scheduler::running_count();
    match db::blocking(move || get_metrics_report(executor::now_ms(), running, 20)).await {
        Ok(report) => AxumJson(report).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn config() -> Response {
    let config = get_active_config();
    let default_retention = config.log_retention_days;
    // 保留窗口取「实际生效」值（界面设置覆盖默认）；读不到沿用旧语义退回默认值。
    let retention = db::blocking(move || {
        Ok(db::get_effective_retention_days(default_retention).unwrap_or(default_retention))
    })
    .await
    .unwrap_or(default_retention);
    AxumJson(json!({
        "logsPageSize": config.logs_page_size,
        "defaultWindowMinutes": config.default_window_minutes,
        "pollIntervalMs": config.poll_interval_ms,
        "logBodyLimitBytes": config.log_body_limit_bytes,
        "requestTimeoutMs": config.request_timeout_ms,
        "logRetentionDays": retention,
    }))
    .into_response()
}

/// 防休眠真实读数（阶段 7 状态机）：期望 desired 与实际 active/state 分开回报，
/// 前端不得把 desired 当 active。
fn prevent_sleep_status_json() -> Json {
    let status = jitter_core::host::prevent_sleep_status();
    json!({
        "desired": status.desired,
        "active": status.active,
        "state": status.state.as_str(),
        "onAcPower": status.on_ac_power,
        "reason": status.reason,
    })
}

fn attach_prevent_sleep_status(mut payload: Json) -> Json {
    payload["preventSleepStatus"] = prevent_sleep_status_json();
    payload
}

async fn get_settings() -> Response {
    let config = get_active_config();
    let default_retention = config.log_retention_days;
    let log_max_rows_per_task = config.log_max_rows_per_task;
    let payload = db::blocking(move || {
        Ok(json!({
            "logRetentionDays": db::get_effective_retention_days(default_retention).unwrap_or(30),
            "logMaxRowsPerTask": log_max_rows_per_task,
            "skipTlsVerify": db::get_skip_tls_verify(),
            "preventSleepOnAc": db::get_prevent_sleep_on_ac(),
        }))
    })
    .await;
    match payload {
        // preventSleepOnAc 保持「期望」语义（兼容旧版），另附真实状态读数。
        Ok(payload) => AxumJson(attach_prevent_sleep_status(payload)).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

#[derive(Deserialize)]
struct SettingsBody {
    #[serde(rename = "logRetentionDays")]
    log_retention_days: Option<i64>,
    #[serde(rename = "skipTlsVerify")]
    skip_tls_verify: Option<bool>,
    #[serde(rename = "preventSleepOnAc")]
    prevent_sleep_on_ac: Option<bool>,
}

async fn update_settings(AxumJson(body): AxumJson<SettingsBody>) -> Response {
    if let Some(days) = body.log_retention_days {
        if !(0..=3650).contains(&days) {
            return bad_request("保留天数必须是 0–3650");
        }
    }
    let days = body.log_retention_days;
    let skip = body.skip_tls_verify;
    let prevent = body.prevent_sleep_on_ac;
    // 三项设置按原顺序写在同一个串行闭包里：任一项失败即中断，
    // 已写入的前面几项保留（与旧实现逐项写入后早退出的结果一致）。
    if let Err(error) = db::blocking(move || {
        if let Some(days) = days {
            db::set_setting(db::LOG_RETENTION_SETTING, Some(&days.to_string()))?;
        }
        if let Some(skip) = skip {
            let value = if skip { "1" } else { "0" };
            db::set_setting(db::SKIP_TLS_VERIFY_SETTING, Some(value))?;
        }
        if let Some(prevent) = prevent {
            let value = if prevent { "1" } else { "0" };
            db::set_setting(db::PREVENT_SLEEP_ON_AC_SETTING, Some(value))?;
        }
        Ok(())
    })
    .await
    {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0);
    }
    if let Some(prevent) = prevent {
        jitter_core::host::set_prevent_sleep(prevent);
    }
    get_settings().await
}

/// 当前主机环境：电源状态、网络连接与本机 IPv4，任务表单用它显示辅助提示。
async fn system_environment() -> Response {
    let environment = jitter_core::host::current_environment();
    let networks: Vec<Json> = environment
        .networks
        .iter()
        .map(|network| {
            json!({
                "name": network.name,
                "kind": network.kind.as_str(),
            })
        })
        .collect();
    // 设置项读库放在闭包里；读不到按旧语义算成「未开启」。
    let prevent_sleep_on_ac = db::blocking(|| Ok(db::get_prevent_sleep_on_ac()))
        .await
        .unwrap_or(false);
    AxumJson(json!({
        "onAcPower": environment.on_ac_power,
        "localIps": environment.local_ips,
        "networks": networks,
        "preventSleepOnAc": prevent_sleep_on_ac,
        "preventSleepStatus": prevent_sleep_status_json(),
    }))
    .into_response()
}

/// 已缓存的节假日年份（设置页可视化 + 表单判断「工作日 / 休息日」选项是否可用）。
async fn system_holiday() -> Response {
    // 节假日缓存首次访问要回填数据库，整段读放在闭包里。
    let payload = db::blocking(|| {
        Ok(json!({
            "years": jitter_core::holiday::list_years(),
            "hasCurrentYear": jitter_core::holiday::has_current_year_data(executor::now_ms()),
            "today": jitter_core::holiday::today_info(executor::now_ms()),
        }))
    })
    .await;
    match payload {
        Ok(payload) => AxumJson(payload).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

/// 某年某月的逐日归类（日历面板：工作日 / 休息日 / 法定节假日 / 调休）。
async fn system_holiday_month(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let now = executor::now_ms();
    // 年份缺数据时 today_info / month_info 会回查数据库，整段读放在同一个闭包里。
    let payload = db::blocking(move || {
        let today = jitter_core::holiday::today_info(now);
        let current_year = today
            .date
            .get(..4)
            .and_then(|value| value.parse::<i32>().ok())
            .unwrap_or(1970);
        let current_month = today
            .date
            .get(5..7)
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(1);
        let year = params
            .get("year")
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|value| (1970..=2999).contains(value))
            .unwrap_or(current_year);
        let month = params
            .get("month")
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| (1..=12).contains(value))
            .unwrap_or(current_month);
        Ok(json!({
            "year": year,
            "month": month,
            "today": today,
            "days": jitter_core::holiday::month_info(year, month),
        }))
    })
    .await;
    match payload {
        Ok(payload) => AxumJson(payload).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

/// 数据库里的全部表（只读浏览用）。
/// 数据库浏览器里隐藏的表。
///
/// 为什么：`auth_credential.hash` 是密码哈希、`auth_sessions.token_hash` 是会话哈希。
/// 它们本身不可逆，但没有任何理由让界面把它们读出来——用户要的是「数据库里扫不出来」，
/// 那么应用自己的浏览功能也不该显示。会话在「设置 → 访问密码」里有脱敏列表。
const HIDDEN_DATABASE_TABLES: [&str; 2] = ["auth_credential", "auth_sessions"];

fn is_hidden_table(table: &str) -> bool {
    HIDDEN_DATABASE_TABLES
        .iter()
        .any(|hidden| hidden.eq_ignore_ascii_case(table.trim()))
}

async fn database_tables() -> Response {
    match db::blocking(|| db::list_database_tables()).await {
        Ok(tables) => {
            let visible: Vec<_> = tables
                .into_iter()
                .filter(|table| !is_hidden_table(&table.name))
                .collect();
            AxumJson(json!({ "tables": visible })).into_response()
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

/// 某张表的一页数据（只读浏览用）。
async fn database_rows(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(table) = params
        .get("table")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    else {
        return bad_request("缺少 table 参数");
    };
    if is_hidden_table(table) {
        return error_response(StatusCode::NOT_FOUND, "表不存在".to_string());
    }
    let table = table.to_string();
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(100);
    let offset = params
        .get("offset")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    match db::blocking(move || db::list_database_rows(&table, limit, offset)).await {
        Ok(rows) => AxumJson(json!(rows)).into_response(),
        Err(error) => error_response(StatusCode::BAD_REQUEST, error.0),
    }
}

/// 手动拉取节假日数据（去年 / 今年 / 明年三年，成功的覆盖本地）。
async fn system_holiday_refresh() -> Response {
    let (refreshed, errors) = jitter_core::holiday::refresh_years().await;
    // 拉取本身在 core 的异步任务里完成；这里读缓存后的结果走闭包。
    let payload = db::blocking(move || {
        Ok(json!({
            "years": jitter_core::holiday::list_years(),
            "hasCurrentYear": jitter_core::holiday::has_current_year_data(executor::now_ms()),
            "today": jitter_core::holiday::today_info(executor::now_ms()),
            "refreshed": refreshed,
            "errors": errors,
        }))
    })
    .await;
    match payload {
        Ok(payload) => AxumJson(payload).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn cleanup_logs(AxumJson(body): AxumJson<Json>) -> Response {
    let wants_all = body.get("all") == Some(&Json::Bool(true));
    let days = body.get("days").filter(|value| !value.is_null());
    let confirm = body.get("confirm").cloned().unwrap_or(Json::Null);
    // 清理范围：None = 全部任务，Some(task_id) = 只清这个任务。
    let task_id = match body.get("task_id").filter(|value| !value.is_null()) {
        Some(Json::String(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Some(_) => return bad_request("task_id 必须是非空字符串"),
        None => None,
    };
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;

    if wants_all && days.is_some() {
        return bad_request("days 与 all 不能同时指定");
    }

    if wants_all {
        if confirm != Json::from("DELETE_ALL") {
            return bad_request("全部清除需要二次确认：confirm 必须为 \"DELETE_ALL\"");
        }
        return match db::blocking(move || db::cleanup_logs(None, task_id.as_deref())).await {
            Ok(outcome) => AxumJson(outcome).into_response(),
            Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
        };
    }

    let Some(days_value) = days else {
        return bad_request("缺少 days");
    };
    let Some(days) = days_value.as_i64() else {
        return bad_request(format!("days 必须是 {} 之一（数字类型）", tier_list()));
    };
    if !jitter_core::db::LOG_CLEANUP_DAYS.contains(&days) {
        return bad_request(format!("days 必须是 {} 之一（数字类型）", tier_list()));
    }
    if confirm != Json::Bool(true) && confirm != Json::from("DELETE") {
        return bad_request("清理前需要二次确认：confirm 必须为 true");
    }
    // 传入的 cutoff 必须来自对应档位的预检（不得放大删除范围或使用过期预检）。
    let cutoff = match body.get("cutoff").filter(|value| !value.is_null()) {
        Some(value) => {
            let expected = executor::now_ms() - days * DAY_MS;
            match value.as_i64() {
                Some(cutoff)
                    if cutoff > 0
                        && cutoff <= expected + 5 * 60_000
                        && cutoff >= expected - DAY_MS =>
                {
                    Some(cutoff)
                }
                _ => {
                    return bad_request(
                        "cutoff 必须来自对应档位的清理预检（不得放大删除范围或使用过期预检）",
                    );
                }
            }
        }
        None => Some(executor::now_ms() - days * DAY_MS),
    };
    match db::blocking(move || db::cleanup_logs(cutoff, task_id.as_deref())).await {
        Ok(outcome) => AxumJson(outcome).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

fn tier_list() -> String {
    jitter_core::db::LOG_CLEANUP_DAYS
        .iter()
        .map(|day| day.to_string())
        .collect::<Vec<String>>()
        .join(" / ")
}

/// 清理预检：`?task_id=xxx` 只统计这个任务，不带则是全部任务。
async fn cleanup_preview(
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let task_id = query
        .get("task_id")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    match db::blocking(move || db::get_log_cleanup_preview(executor::now_ms(), task_id.as_deref()))
        .await
    {
        Ok(preview) => AxumJson(preview).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn test_request(AxumJson(body): AxumJson<Json>) -> Response {
    let object = match body.as_object() {
        Some(object) => object.clone(),
        None => return bad_request("请求体必须是 JSON 对象"),
    };
    let Some(curl) = object.get("curl").and_then(|value| value.as_str()) else {
        return bad_request("请提供 curl 命令");
    };
    let spec = match parse_curl_command(curl) {
        Ok(spec) => spec,
        Err(error) => return bad_request(error.0),
    };
    let outcome = executor::execute_test_request(&spec).await;
    AxumJson(json!({ "result": outcome })).into_response()
}

// ---------------------------------------------------------------------------
// 调度预览 / 测试台 / 测试留档
// ---------------------------------------------------------------------------

/// 「这实际上什么时候会跑？」表单预览。
async fn schedule_preview(AxumJson(body): AxumJson<Json>) -> Response {
    let object = match body.as_object() {
        Some(object) => object.clone(),
        None => return bad_request("请求体必须是 JSON 对象"),
    };
    let fields = JsonMap::from_iter([
        (
            "schedule_kind".to_string(),
            object.get("schedule_kind").cloned().unwrap_or(Json::Null),
        ),
        (
            "window_start".to_string(),
            Json::String(
                object
                    .get("window_start")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string(),
            ),
        ),
        (
            "window_end".to_string(),
            Json::String(
                object
                    .get("window_end")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string(),
            ),
        ),
        (
            "daily_jitter_minutes".to_string(),
            object
                .get("daily_jitter_minutes")
                .cloned()
                .unwrap_or(Json::Null),
        ),
        (
            "interval_seconds".to_string(),
            object
                .get("interval_seconds")
                .cloned()
                .unwrap_or(Json::Null),
        ),
        (
            "interval_jitter_seconds".to_string(),
            object
                .get("interval_jitter_seconds")
                .cloned()
                .unwrap_or(Json::Null),
        ),
        (
            "interval_start_at".to_string(),
            object
                .get("interval_start_at")
                .cloned()
                .unwrap_or(Json::Null),
        ),
    ]);
    let schedule = match build_schedule(&fields) {
        Ok(schedule) => schedule,
        Err(error) => return bad_request(error.0),
    };
    // 表单要 7 条；封顶以免一个手滑返回上千条。
    let count = body
        .get("count")
        .and_then(|value| value.as_i64())
        .map(|count| count.clamp(1, 20))
        .unwrap_or(7) as usize;
    let preview = jitter_core::schedule::preview_schedule(&schedule, executor::now_ms(), count);
    let window = schedule.window.as_ref().map(
        |window| json!({ "start": window.start, "end": window.end, "instant": window.instant }),
    );
    AxumJson(json!({
        "ok": true,
        "kind": schedule.kind.as_str(),
        "description": preview.description,
        "next": preview.next,
        "window": window,
        "jitter_minutes": schedule.jitter_minutes,
    }))
    .into_response()
}

/// 统一测试台：解析 → 本地判断 → 前置判断 → 主请求 → 判定 → 通知，
/// 一条时间线返回；不写执行记录。带 task_id 时把这次测试留档（最近 10 次）。
async fn test_bench_run(AxumJson(body): AxumJson<Json>) -> Response {
    if !body.is_object() {
        return bad_request("请求体必须是 JSON 对象");
    }
    // 新协议：显式 draft 模式（幂等 attemptId + 独立历史 + debug 限额）。
    // 旧载荷（无 mode:'draft'）完全走下面原有的解析/留档逻辑。
    if body.get("mode").and_then(Json::as_str) == Some("draft") {
        return test_bench_run_draft(body).await;
    }
    let result = jitter_core::testbench::run_test_bench(&body).await;

    let mut test_run_id: Option<i64> = None;
    let task_id = body
        .get("task_id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    if let Some(task_id) = task_id {
        // 序列化在 async 侧做（纯计算），存在性检查与留档写入放在同一个闭包里，
        // 保持「任务还在 → 才留档」这个旧判定与写入的先后关系。
        let ok = !result.summary.skipped
            && result.summary.matched
            && result.summary.error.is_none()
            && !result.summary.notify_failed;
        let summary = serde_json::to_string(&result.summary).unwrap_or_else(|_| "{}".to_string());
        let steps = serde_json::to_string(&result.steps).unwrap_or_else(|_| "[]".to_string());
        test_run_id = db::blocking(move || {
            if db::get_task(&task_id).ok().flatten().is_none() {
                return Ok(None);
            }
            Ok(
                match db::insert_test_run(&task_id, ok, &summary, &steps, executor::now_ms()) {
                    Ok(id) => Some(id),
                    Err(error) => {
                        tracing::error!("保存测试记录失败: {error}");
                        None
                    }
                },
            )
        })
        .await
        .unwrap_or(None);
    }
    AxumJson(json!({ "result": result, "test_run_id": test_run_id })).into_response()
}

fn parse_json_column(raw: &str) -> Json {
    serde_json::from_str(raw).unwrap_or(Json::Null)
}

/// 某个任务的测试留档（最近 10 次的概要）。
async fn task_test_runs(Path(id): Path<String>) -> Response {
    match db::blocking(move || {
        if db::get_task(&id).ok().flatten().is_none() {
            return Ok(None);
        }
        let runs: Vec<Json> = db::list_test_runs(&id, 10)
            .unwrap_or_default()
            .into_iter()
            .map(|run| {
                json!({
                    "id": run.id,
                    "created_at": run.created_at,
                    "ok": run.ok,
                    "summary": parse_json_column(&run.summary),
                })
            })
            .collect();
        Ok(Some(runs))
    })
    .await
    {
        Ok(Some(runs)) => AxumJson(json!({ "runs": runs })).into_response(),
        Ok(None) => not_found(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

/// 单条测试留档（含全部步骤）。
async fn test_run_detail(Path(id): Path<String>) -> Response {
    let Ok(log_id) = id.parse::<i64>() else {
        return bad_request("测试记录 ID 无效");
    };
    match db::blocking(move || {
        Ok(match db::get_test_run(log_id)? {
            Some(run) => Some(json!({
                "id": run.id,
                "task_id": run.task_id,
                "created_at": run.created_at,
                "ok": run.ok,
                "summary": parse_json_column(&run.summary),
                "steps": parse_json_column(&run.steps),
            })),
            None => None,
        })
    })
    .await
    {
        Ok(Some(run)) => AxumJson(json!({ "run": run })).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "测试记录不存在"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

/// 健康检查：顺带回报运行时长、路径与最近一次错误，界面据此提示用户。
async fn health(peer: Option<ConnectInfo<std::net::SocketAddr>>, headers: HeaderMap) -> Response {
    // 「数据库能不能读」必须真的在数据库上探一次，读不动就报 503。
    let db_ok = db::blocking(|| Ok(db::list_tasks().is_ok()))
        .await
        .unwrap_or(false);
    // 这个接口在登录前也要能访问（探活、登录页显示在线状态），
    // 所以它挂着「未登录时只回最小信息」的裁剪逻辑，见 health_response。
    let authenticated = crate::auth::request_authenticated(peer, &headers).await;
    health_response(db_ok, authenticated)
}

/// `authenticated = false` 时只回「服务还活着」的最小信息。
///
/// 为什么裁剪：`dbPath` / `logDir` / `lastError` 是本机路径与内部错误，
/// 没必要给一个还没通过访问密码的人看。`preventSleep` 留下——前端靠它显示防休眠状态，
/// 且不含任何路径。
fn health_response(db_ok: bool, authenticated: bool) -> Response {
    let config = get_active_config();
    let last_error = last_error_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let status = if db_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let mut payload = json!({
        "ok": db_ok,
        "now": executor::now_ms(),
        "version": jitter_core::VERSION,
        "uptimeMs": started_at().elapsed().as_millis() as u64,
        "dbOk": db_ok,
        // 防休眠真实读数：health 轮询顺带回报 active/degraded。
        "preventSleep": prevent_sleep_status_json(),
    });
    if authenticated {
        payload["dbPath"] = json!(config.db_path);
        payload["logDir"] =
            json!(jitter_core::logging::log_dir(&config.db_path).to_string_lossy().to_string());
        payload["lastError"] = match last_error {
            Some((at, message)) => json!({ "at": at, "message": message }),
            None => Json::Null,
        };
    }
    (status, AxumJson(payload)).into_response()
}

/// 运行日志文件列表（界面「运行日志」面板用）。
async fn system_logs() -> Response {
    let dir = jitter_core::logging::log_dir(&get_active_config().db_path);
    AxumJson(json!({
        "dir": dir.to_string_lossy(),
        "retentionDays": jitter_core::logging::retention_days_from_env(),
        "files": jitter_core::logging::list_files(&dir),
    }))
    .into_response()
}

/// 读取某个运行日志的一段内容。
async fn system_log_file(
    Path(name): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let dir = jitter_core::logging::log_dir(&get_active_config().db_path);
    let offset = params
        .get("offset")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(64 * 1024);
    match jitter_core::logging::read_file(&dir, &name, offset, limit) {
        Ok(chunk) => AxumJson(json!(chunk)).into_response(),
        Err(message) => error_response_with_hint(
            StatusCode::BAD_REQUEST,
            message,
            "请在「运行日志」面板里重新选择日志文件。",
        ),
    }
}

/// 首页与静态资源：从嵌入的 web/dist 读取。
fn static_file(path: &str, immutable: bool) -> Response {
    let Some(file) = WEB_DIST.get_file(path) else {
        return missing_asset_page(path);
    };
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let cache = if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, mime.as_ref()),
            (header::CACHE_CONTROL, cache),
        ],
        file.contents(),
    )
        .into_response()
}

/// 前端资源缺失时的可读兜底页：告诉用户发生了什么、怎么修。
///
/// 正常不会走到；构建产物没打进去时，至少别给用户一个空白页。
fn missing_asset_page(path: &str) -> Response {
    tracing::error!("前端资源缺失: {path}");
    let html = r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Jitter · 界面文件缺失</title>
<style>
body{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC","Microsoft YaHei",sans-serif;
background:#f5f6f8;color:#18212f;margin:0;padding:40px 20px;display:flex;justify-content:center}
.card{background:#fff;border:1px solid #e4e7ec;border-radius:12px;padding:28px 32px;max-width:560px}
h1{font-size:19px;margin:0 0 10px}
p{font-size:14px;line-height:1.8;color:#3b475c}
li{font-size:13.5px;line-height:1.9;color:#3b475c}
code{background:#f1f4f9;border-radius:4px;padding:1px 5px;font-size:12.5px}
</style></head><body><div class="card">
<h1>界面文件缺失，Jitter 后台仍在运行</h1>
<p>程序本体启动正常，但打包时没有带上网页资源（缺少 <code>web/dist</code>），所以界面打不开。
调度器仍在按计划执行任务，数据库也没有损坏。</p>
<p>可以这样处理：</p>
<ol>
<li>重新下载或重新安装一次 Jitter（覆盖安装即可）。</li>
<li>如果你是自己构建的：先在 <code>web/</code> 目录执行 <code>bun install &amp;&amp; bun run build</code>，
再回到 <code>rust/</code> 执行 <code>cargo build --release -p jitter-app</code>。</li>
<li>仍然不行的话，把下面的日志目录内容发出来，便于定位：</li>
</ol>
<p id="logdir">日志目录：正在获取…</p>
<p><a href="/api/system/logs">查看运行日志接口</a> · <a href="/api/health">查看服务状态</a></p>
</div>
<script>fetch('/api/system/logs').then(r=>r.json()).then(d=>{const el=document.getElementById('logdir');
if(el&&d&&d.dir)el.textContent='日志目录：'+d.dir;}).catch(()=>{});</script>
</body></html>"#;
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response()
}

async fn index() -> Response {
    static_file("index.html", false)
}

/// Vite 生成的带哈希资源：可长期缓存。
async fn asset(Path(path): Path<String>) -> Response {
    static_file(&format!("assets/{path}"), true)
}

// ---------------------------------------------------------------------------
// 系统 / 自启 / 退出
// ---------------------------------------------------------------------------

fn current_db_path() -> std::path::PathBuf {
    std::path::PathBuf::from(get_active_config().db_path)
}

/// 设置页展示的安装信息（版本 / 路径 / 自启状态）。
async fn system_info() -> Response {
    let port = ACTUAL_PORT.load(Ordering::Relaxed);
    let info = system::get_system_info(port, &get_active_config().db_path);
    AxumJson(info).into_response()
}

#[derive(Deserialize)]
struct AutostartBody {
    enabled: Option<bool>,
}

async fn set_autostart_handler(AxumJson(body): AxumJson<AutostartBody>) -> Response {
    let enabled = body.enabled.unwrap_or(false);
    match system::set_autostart(enabled) {
        Ok(()) => {
            let actual = system::is_autostart_enabled();
            crate::runtime::publish_autostart_changed(actual);
            AxumJson(json!({ "ok": true, "autostart": actual })).into_response()
        }
        Err(message) => bad_request(message),
    }
}

/// 退出：托盘菜单与设置页共用。
///
/// 取消退出令牌会走同一条优雅关停路径（先停止接新请求、等在途请求结束）。
async fn quit() -> Response {
    crate::quit_token().cancel();
    AxumJson(json!({ "ok": true })).into_response()
}

/// 重启：先拉起替代进程（它会等端口与单实例锁），再退出自己。
///
/// 为什么不直接 `exec` 自己：新进程需要等旧进程释放端口与单实例锁，
/// 这段「交接」在启动侧已经有成熟实现（`JITTER_STARTUP_HANDOFF_MS`），复用即可。
async fn restart() -> Response {
    match crate::service::spawn_replacement() {
        Ok(pid) => {
            tracing::info!("收到页面重启请求，已拉起新进程 pid {pid}");
            let cancelled = crate::quit_token().clone();
            // 先让响应发出去，再关停（否则页面拿不到 200，只能看到连接被断开）。
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                cancelled.cancel();
            });
            AxumJson(json!({ "ok": true, "pid": pid })).into_response()
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error),
    }
}

// ---------------------------------------------------------------------------
// 备份 / 导出 / 导入 / 恢复
// ---------------------------------------------------------------------------

async fn backup_list() -> Response {
    let db_path = current_db_path();
    AxumJson(json!({
        "backups": backup::list_backups(&db_path),
        "backup_dir": backup::get_backup_dir(&db_path).to_string_lossy(),
    }))
    .into_response()
}

async fn backup_create() -> Response {
    let db_path = current_db_path();
    // 快照要在库里跑 wal_checkpoint + VACUUM INTO，整段挪进串行闭包，
    // 既不挡 async worker，也保证快照期间没有别的写插进来。
    let create = db::blocking(move || {
        backup::create_backup(&db_path, backup::now_ms()).map_err(|error| db::DbError(error.0))
    })
    .await;
    match create {
        Ok(entry) => AxumJson(json!({ "ok": true, "backup": entry })).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn backup_download(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let db_path = current_db_path();
    let name = params.get("name").cloned().unwrap_or_default();
    let target = match backup::resolve_backup_path(&db_path, &name) {
        Ok(target) => target,
        Err(error) => return bad_request(error.0),
    };
    if !target.exists() {
        return error_response(StatusCode::NOT_FOUND, format!("备份不存在: {name}"));
    }
    match tokio::fs::read(&target).await {
        Ok(bytes) => Response::builder()
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            )
            .body(axum::body::Body::from(bytes))
            .expect("download response"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn backup_upload(
    Query(params): Query<std::collections::HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let name = params
        .get("name")
        .cloned()
        .unwrap_or_default()
        .trim()
        .to_string();
    if name.is_empty() {
        return bad_request("缺少文件名（?name=）");
    }
    let db_path = current_db_path();
    // 落盘 + 只读打开校验都是重活，整体放进阻塞闭包；错误仍按旧语义回 400。
    let name_for_db = name.clone();
    let save = db::blocking(move || {
        backup::save_uploaded_backup(&db_path, &name_for_db, &body)
            .map_err(|error| db::DbError(error.0))
    })
    .await;
    match save {
        Ok(entry) => AxumJson(json!({ "ok": true, "backup": entry })).into_response(),
        Err(error) => bad_request(error.0),
    }
}

#[derive(Deserialize)]
struct BackupNameBody {
    name: Option<String>,
}

async fn backup_delete(AxumJson(body): AxumJson<BackupNameBody>) -> Response {
    let Some(name) = body.name.filter(|value| !value.is_empty()) else {
        return bad_request("缺少 name");
    };
    match backup::delete_backup(&current_db_path(), &name) {
        Ok(()) => AxumJson(json!({ "ok": true })).into_response(),
        // TS 版把「不存在」与非法名都映射到 404。
        Err(error) => error_response(StatusCode::NOT_FOUND, error.0),
    }
}

async fn restart_service_after_restore(db_path: &str) -> Result<(), String> {
    let path = db_path.to_string();
    // 重新开库（建表 + 迁移）是同步 SQLite 工作，放进阻塞闭包。
    db::blocking(move || db::init_db(Some(&path)).map_err(|error| db::DbError(error.0)))
        .await
        .map_err(|error| format!("数据库重新打开失败：{error}"))?;
    crate::content_migration::enable_content_storage_writes()
        .await
        .map_err(|error| format!("日志内容双写启用失败：{error}"))?;
    scheduler::start()
        .await
        .map_err(|error| format!("调度重新启动失败：{error:#}"))?;
    crate::content_migration::notify_content_storage_migration();
    // 恢复会把整个库换掉：密码、会话、authMode 全都跟着换了。
    // 不失效缓存的话，运行中的进程会继续用旧模式判断——
    // 旧模式是 enabled 而新库没有密码 → 所有人都登不进去；
    // 旧模式是 disabled 而新库有密码 → 鉴权形同虚设，直到重启为止。
    jitter_core::auth::invalidate_mode_cache();
    let _ = db::blocking(|| {
        // 顺手预热新库的模式，避免第一个请求替我们查库。
        jitter_core::auth::cached_mode();
        Ok(())
    })
    .await;
    Ok(())
}

fn restore_failure(
    restore_error: &str,
    rollback: Result<bool, String>,
    recovery: Result<(), String>,
) -> (StatusCode, String) {
    let (status, message) = match rollback {
        Ok(true) => (
            StatusCode::CONFLICT,
            format!("恢复失败，数据库已回滚：{restore_error}"),
        ),
        Ok(false) => (
            StatusCode::CONFLICT,
            format!("恢复失败，且没有可回滚副本：{restore_error}"),
        ),
        Err(rollback_error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("恢复失败，回滚也失败：{restore_error}；{rollback_error}"),
        ),
    };
    match recovery {
        Ok(()) => (status, message),
        Err(recovery_error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{message}；服务恢复失败：{recovery_error}。请重启 Jitter 后再检查数据。"),
        ),
    }
}

/// 恢复备份：校验 → 停调度 → 安全快照 → 关库 → 换文件 → 重新初始化 → 重启调度。
async fn backup_restore(AxumJson(body): AxumJson<BackupNameBody>) -> Response {
    let Some(name) = body.name.filter(|value| !value.is_empty()) else {
        return bad_request("缺少 name");
    };
    // 请求断开不能撤回已经关库的恢复；丢弃 JoinHandle 也不会取消后台任务。
    match tokio::spawn(restore_backup(name)).await {
        Ok(response) => response,
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("恢复任务异常终止，请检查数据库状态：{error}"),
        ),
    }
}

async fn restore_backup(name: String) -> Response {
    let _restore_permit = RESTORE_GATE.write().await;
    let db_path = current_db_path();
    let db_path_string = get_active_config().db_path.clone();
    // 校验要只读打开 SQLite 跑 quick_check，放进闭包；失败仍按旧语义回 400。
    let validate_path = db_path.clone();
    let validate_name = name.clone();
    let backup_path = match db::blocking(move || {
        backup::validate_restore_backup(&validate_path, &validate_name)
            .map_err(|error| db::DbError(error.0))
    })
    .await
    {
        Ok(path) => path,
        Err(error) => return bad_request(error.0),
    };

    scheduler::stop().await;
    // 安全快照与关库必须在同一个串行闭包里：快照落地后立刻释放连接，
    // 中间不会插入别的读写，也不会有别的请求把库重新打开。
    let snapshot_path = db_path.clone();
    let snapshot = db::blocking(move || {
        let safety = backup::create_backup(&snapshot_path, backup::now_ms())
            .map_err(|error| db::DbError(error.0))?;
        db::close_db();
        Ok(safety)
    })
    .await;
    let safety_name = match snapshot {
        Ok(safety) => safety.name,
        Err(error) => {
            let recovery = restart_service_after_restore(&db_path_string).await;
            let (status, message) = match recovery {
                Ok(()) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("恢复失败，无法创建安全快照：{}", error.0),
                ),
                Err(recovery_error) => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!(
                        "恢复失败，无法创建安全快照：{}；服务恢复失败：{recovery_error}。请重启 Jitter 后再检查数据。",
                        error.0
                    ),
                ),
            };
            return error_response(status, message);
        }
    };
    #[cfg(test)]
    crate::api::tests::lifecycle_test_gate().await;
    // 换文件（含拷贝与二次校验）也是重活，且此时库已关闭，串行闭包足够安全。
    let swap_db_path = db_path.clone();
    let swap_backup = backup_path.clone();
    let swap = db::blocking(move || {
        backup::swap_database_with_version(&swap_db_path, &swap_backup, db::SCHEMA_VERSION)
            .map_err(|error| db::DbError(error.0))
    })
    .await;
    if let Err(error) = swap {
        if let Err(recovery_error) = restart_service_after_restore(&db_path_string).await {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "恢复失败：{}；服务恢复失败：{recovery_error}。请重启 Jitter 后再检查数据。",
                    error.0
                ),
            );
        }
        return conflict(error.0);
    }

    let restored: Result<(), String> = restart_service_after_restore(&db_path_string).await;

    match restored {
        Ok(()) => {
            let finalize_path = db_path.clone();
            let finalize = db::blocking(move || {
                backup::finalize_swap(&finalize_path).map_err(|error| db::DbError(error.0))
            })
            .await;
            if let Err(error) = finalize {
                tracing::warn!("恢复成功，但清理安全副本失败: {error}");
            }
            AxumJson(json!({
                "ok": true,
                "message": format!("已恢复 {name}；恢复前的数据保存在 {}", safety_name),
                "safety_backup": safety_name,
            }))
            .into_response()
        }
        Err(error) => {
            tracing::error!("恢复备份失败，正在回滚: {error}");
            scheduler::stop().await;
            // 关库与还原安全副本同处一个闭包，回滚期间不会有请求重新开库。
            let rollback_path = db_path.clone();
            let rollback = db::blocking(move || {
                db::close_db();
                backup::rollback_swap(&rollback_path).map_err(|error| db::DbError(error.0))
            })
            .await
            .map_err(|error| error.0);
            let recovery = restart_service_after_restore(&db_path_string).await;
            let (status, message) = restore_failure(&error, rollback, recovery);
            error_response(status, message)
        }
    }
}

// ---------------------------------------------------------------------------
// 自动升级
// ---------------------------------------------------------------------------

async fn update_check() -> Response {
    let info = updater::check_for_update().await;
    AxumJson(info).into_response()
}

async fn update_progress() -> Response {
    AxumJson(updater::get_update_progress()).into_response()
}

#[derive(Deserialize)]
struct UpdateApplyBody {
    confirm: Option<bool>,
}

async fn update_apply(AxumJson(body): AxumJson<UpdateApplyBody>) -> Response {
    update_apply_using(
        body,
        || updater::check_for_update(),
        |info| async move { updater::apply_update(&info).await },
        || crate::quit_token().cancel(),
    )
    .await
}

async fn update_apply_using<C, CF, A, AF, S>(
    body: UpdateApplyBody,
    check: C,
    apply: A,
    shutdown: S,
) -> Response
where
    C: FnOnce() -> CF,
    CF: std::future::Future<Output = updater::UpdateInfo>,
    A: FnOnce(updater::UpdateInfo) -> AF + Send + 'static,
    AF: std::future::Future<Output = (bool, bool, String)> + Send + 'static,
    S: FnOnce() + Send + 'static,
{
    if body.confirm != Some(true) {
        return AxumJson(json!({ "ok": false, "message": "需要确认后才能升级" })).into_response();
    }
    let info = check().await;
    // 文件替换一旦开始，请求断开不能撤回安装或撤销随后的进程退出。
    let result = tokio::spawn(async move {
        let (installed, should_shutdown, message) = apply(info).await;
        if should_shutdown {
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                tracing::info!("升级完成，开始优雅关停");
                shutdown();
            });
        }
        (installed, should_shutdown, message)
    })
    .await;
    let (installed, should_shutdown, message) = match result {
        Ok(result) => result,
        Err(error) => (
            false,
            false,
            format!("升级任务异常终止，请检查程序文件状态：{error}"),
        ),
    };
    AxumJson(json!({
        "ok": should_shutdown,
        "installed": installed,
        "message": message
    }))
    .into_response()
}

fn uuid() -> String {
    // 无需外部 uuid crate：时间 + 计数器的伪 UUID 足够（与 TS 的 randomUUID 同为字符串 id）。
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let now = executor::now_ms();
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let random = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.subsec_nanos())
        .unwrap_or(0);
    format!("{now:016x}-{seq:06x}{random:08x}")
}

thread_local! {
    static RAND_STATE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// 线程局部的 xorshift64* 随机数（不引第三方 crate），返回 0..1 的浮点。
fn rand_thread() -> impl FnMut() -> f64 {
    || {
        RAND_STATE.with(|state| {
            let mut seed = state.get();
            if seed == 0 {
                seed = (executor::now_ms() as u64)
                    ^ ((std::process::id() as u64) << 32)
                    ^ 0x9E37_79B9_7F4A_7C15;
            }
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            state.set(seed);
            let value = seed.wrapping_mul(0x2545_F491_4F6C_DD1D);
            (value >> 11) as f64 / (1u64 << 53) as f64
        })
    }
}

fn split_host_port(value: &str) -> Option<(&str, Option<u16>)> {
    let value = value.trim();
    if value.is_empty()
        || value.contains(['/', '@', '?', '#'])
        || value.chars().any(char::is_whitespace)
    {
        return None;
    }
    if let Some(rest) = value.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let suffix = &rest[end + 1..];
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':')?.parse::<u16>().ok()?)
        };
        return Some((host, port));
    }
    match value.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => Some((host, Some(port.parse::<u16>().ok()?))),
        Some(_) => None,
        None => Some((value, None)),
    }
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// 是否是合法的 DNS 主机名（RFC 1123 标签规则）。
///
/// 绑定 `0.0.0.0` 时要放行内网域名（`http://jitter.corp.local:8080`），
/// 但又不能放行任意字符串——Host 头是请求方可控的，乱收等于默认信任所有人。
fn is_dns_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
    })
}

/// Host 头是否可接受。
///
/// 规则（按优先级）：
/// 1. 端口必须与实际监听端口一致（这一条永远生效，DNS rebinding 的强度不降）；
/// 2. 配了 `allowedHosts` 就只认名单里的主机名，外加回环地址（本机排查用）；
/// 3. 绑定回环地址时只认回环主机名（与旧版行为一致）；
/// 4. 绑定通配地址（`0.0.0.0` / `::`）时放行任意具体 IP 与合法主机名——
///    这是服务器部署的常态，内网里用 IP 或用域名访问都要能开；
/// 5. 绑定具体地址时只认该地址。
fn host_is_allowed(
    host_header: &str,
    bound_host: &str,
    actual_port: u16,
    allowed_hosts: &[String],
    trust_proxy: bool,
) -> bool {
    let Some((host, port)) = split_host_port(host_header) else {
        return false;
    };
    let host = host
        .trim_matches('[')
        .trim_matches(']')
        .to_ascii_lowercase();
    let bound = bound_host
        .trim_matches('[')
        .trim_matches(']')
        .to_ascii_lowercase();
    let host_allowed = if !allowed_hosts.is_empty() {
        is_loopback_host(&host)
            || allowed_hosts
                .iter()
                .any(|allowed| allowed.trim().eq_ignore_ascii_case(&host))
    } else if is_loopback_host(&bound) {
        is_loopback_host(&host)
    } else if matches!(bound.as_str(), "0.0.0.0" | "::") {
        match host.parse::<std::net::IpAddr>() {
            Ok(ip) => !ip.is_unspecified(),
            Err(_) => is_dns_hostname(&host),
        }
    } else {
        host == bound
    };
    if !host_allowed {
        return false;
    }
    // 直连时 Host 端口必须等于实际监听端口；反向代理终止 TLS / 监听标准端口时，
    // 浏览器 Host 不带端口（或带 80/443），内部端口与外部端口天然不同。
    // 只有显式信任代理时才放行；配置了 allowedHosts 时也允许反代使用自定义外部端口。
    if port.unwrap_or(80) == actual_port {
        return true;
    }
    trust_proxy
        && (port.is_none()
            || matches!(port, Some(80) | Some(443))
            || !allowed_hosts.is_empty())
}

fn origin_is_allowed(origin: &str, host_header: &str) -> bool {
    let Some((scheme, authority)) = origin
        .strip_prefix("http://")
        .map(|value| ("http", value))
        .or_else(|| origin.strip_prefix("https://").map(|value| ("https", value)))
    else {
        return false;
    };
    let default_port = if scheme == "https" { 443 } else { 80 };
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    let Some((origin_host, origin_port)) = split_host_port(authority) else {
        return false;
    };
    let Some((host, host_port)) = split_host_port(host_header) else {
        return false;
    };
    origin_host.eq_ignore_ascii_case(host)
        && origin_port.unwrap_or(default_port) == host_port.unwrap_or(default_port)
}

/// 使用独立转换任务收尾的路由：恢复门的读许可由转换任务自己获取。
///
/// 这些路由的请求侧必须不再共享持有读锁，否则一旦 restore 排队写锁，
/// 转换任务排在写锁之后、请求又等待转换任务，会形成三方死锁。
fn is_detached_transition_route(method: &axum::http::Method, path: &str) -> bool {
    if method == axum::http::Method::PUT || method == axum::http::Method::DELETE {
        return path.starts_with("/api/tasks/");
    }
    if method == axum::http::Method::POST {
        return path == "/api/tasks"
            || (path.starts_with("/api/tasks/")
                && (path.ends_with("/stop") || path.ends_with("/start")));
    }
    false
}

async fn local_boundary_middleware(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let is_restore = path == "/api/backup/restore";
    // 手动执行由调度器负责准入、取消与收尾，不能长期占住恢复写闸。
    let is_scheduler_run = request.method() == axum::http::Method::POST
        && path.starts_with("/api/tasks/")
        && path.ends_with("/run");
    // 转换路由的恢复门读许可移入独立转换任务，请求侧不持有，取消即失效的问题不复存在。
    let is_detached_transition = is_detached_transition_route(request.method(), path);
    let _write_permit = if request.method() != axum::http::Method::GET
        && request.method() != axum::http::Method::HEAD
        && !is_restore
        && !is_scheduler_run
        && !is_detached_transition
    {
        Some(RESTORE_GATE.read().await)
    } else {
        None
    };
    let config = get_active_config();
    let port = ACTUAL_PORT.load(Ordering::Relaxed);
    let Some(host) = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return (StatusCode::FORBIDDEN, "缺少 Host 请求头").into_response();
    };
    if !host_is_allowed(
        host,
        &config.host,
        port,
        &config.allowed_hosts,
        config.trust_proxy,
    ) {
        return (StatusCode::FORBIDDEN, "Host 与本机监听地址不匹配").into_response();
    }
    if let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        if !origin_is_allowed(origin, host) {
            return (StatusCode::FORBIDDEN, "Origin 与本机页面不匹配").into_response();
        }
    }
    next.run(request).await
}

pub fn build_router() -> Router {
    Router::new()
        .route("/", get(index))
        .route("/assets/*path", get(asset))
        .route("/api/health", get(health))
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/tasks/reorder", post(reorder_tasks))
        .route(
            "/api/tasks/:id",
            get(get_task).put(update_task).delete(delete_task),
        )
        .route("/api/tasks/:id/stop", post(stop_task))
        .route("/api/tasks/:id/start", post(start_task))
        .route("/api/tasks/:id/run", post(run_task))
        .route("/api/tasks/:id/pause", post(pause_task))
        .route("/api/tasks/:id/resume", post(resume_task))
        .route("/api/tasks/:id/logs", get(list_logs))
        .route("/api/tasks/:id/view", get(get_task_view))
        .route("/api/tasks/:id/view/preview", post(preview_task_view))
        .route(
            "/api/view/templates",
            get(list_view_templates_route).post(create_view_template),
        )
        .route(
            "/api/view/templates/:id",
            put(update_view_template).delete(delete_view_template),
        )
        .route(
            "/api/view/templates/:id/duplicate",
            post(duplicate_view_template),
        )
        .route("/api/view/templates/:id/reset", post(reset_builtin_template))
        .route("/api/view/infer", post(infer_view_template))
        .route("/api/logs/:id", get(get_log_detail))
        .route("/api/metrics", get(metrics))
        .route("/api/config", get(config))
        .route("/api/settings", get(get_settings).post(update_settings))
        .route("/api/logs/cleanup", post(cleanup_logs))
        .route("/api/logs/cleanup/preview", get(cleanup_preview))
        .route("/api/schedule/preview", post(schedule_preview))
        .route("/api/test", post(test_request))
        .route("/api/test/run", post(test_bench_run))
        .route("/api/tasks/:id/test-runs", get(task_test_runs))
        .route("/api/test-runs/:id", get(test_run_detail))
        // ---- 接口调试工作区（2026-12-21）：解析/预览/历史/接口库/环境变量 ----
        .route("/api/requests/parse", post(request_parse))
        .route("/api/requests/preview", post(request_preview))
        .route("/api/requests/task-draft/:taskId", get(request_task_draft))
        .route("/api/tasks/:id/request-history", get(task_request_history))
        .route(
            "/api/request-history/cleanup/preview",
            post(request_history_cleanup_preview),
        )
        .route("/api/request-history/cleanup", post(request_history_cleanup))
        .route(
            "/api/request-history/:id",
            get(request_history_detail)
                .patch(request_history_patch)
                .delete(request_history_delete),
        )
        .route("/api/request-history", get(request_history_list))
        .route(
            "/api/request-collections",
            get(request_collections_list).post(request_collection_create),
        )
        .route(
            "/api/request-collections/:id",
            put(request_collection_update).delete(request_collection_delete),
        )
        .route(
            "/api/saved-requests",
            get(saved_requests_list).post(saved_request_create),
        )
        .route(
            "/api/saved-requests/:id",
            get(saved_request_detail)
                .put(saved_request_update)
                .delete(saved_request_delete),
        )
        .route(
            "/api/request-environments",
            get(request_environments_list).post(request_environment_create),
        )
        .route(
            "/api/request-environments/:id",
            put(request_environment_update).delete(request_environment_delete),
        )
        .route(
            "/api/request-variables",
            get(request_variables_get)
                .put(request_variables_put)
                // 前端现有客户端用 POST 调同一保存入口；PUT 是契约主路径，两者等价。
                .post(request_variables_put),
        )
        .route("/api/system", get(system_info))
        .route("/api/system/environment", get(system_environment))
        .route("/api/system/logs", get(system_logs))
        .route("/api/system/logs/:name", get(system_log_file))
        .route("/api/system/holiday", get(system_holiday))
        .route("/api/system/holiday/month", get(system_holiday_month))
        .route("/api/system/holiday/refresh", post(system_holiday_refresh))
        .route("/api/database/tables", get(database_tables))
        .route("/api/database/rows", get(database_rows))
        .route("/api/system/autostart", post(set_autostart_handler))
        .route("/api/quit", post(quit))
        .route("/api/restart", post(restart))
        .route("/api/backup/list", get(backup_list))
        .route("/api/backup", post(backup_create))
        .route("/api/backup/download", get(backup_download))
        .route("/api/backup/upload", post(backup_upload))
        .route("/api/backup/delete", post(backup_delete))
        .route("/api/backup/restore", post(backup_restore))
        .route("/api/update/check", get(update_check))
        .route("/api/update/progress", get(update_progress))
        .route("/api/update/apply", post(update_apply))
        .merge(crate::runtime::runtime_router())
        .merge(crate::auth::auth_router())
        // 备份导入可能携带大文件（数据库快照）。
        .layer(axum::extract::DefaultBodyLimit::max(256 * 1024 * 1024))
        // 访问密码：必须在 `merge` 之后挂，否则运行时路由会绕过鉴权。
        // 顺序：local_boundary（最外层，最便宜）→ 鉴权 → 路由。
        .layer(middleware::from_fn(crate::auth::require_session))
        .layer(middleware::from_fn(local_boundary_middleware))
}

// ===========================================================================
// 接口调试工作区 API（2026-12-21）：解析/预览、历史、接口库、环境与变量
// ===========================================================================

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const REQUEST_HISTORY_DEFAULT_KEEP_DAYS: i64 = 180;
const WORKSPACE_SOURCES: [&str; 6] = ["curl", "manual", "history", "saved", "task", "debug"];

fn workspace_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let message = message.into();
    record_by_status(status, &message);
    (status, AxumJson(json!({ "code": code, "error": message }))).into_response()
}

fn workspace_bad_request(code: &str, message: impl Into<String>, field: Option<&str>) -> Response {
    let message = message.into();
    record_by_status(StatusCode::BAD_REQUEST, &message);
    let mut body = json!({ "code": code, "error": message });
    if let Some(field) = field {
        if let Some(object) = body.as_object_mut() {
            object.insert("field".to_string(), Json::String(field.to_string()));
        }
    }
    (StatusCode::BAD_REQUEST, AxumJson(body)).into_response()
}

fn workspace_not_found(message: &str) -> Response {
    workspace_error(StatusCode::NOT_FOUND, "NOT_FOUND", message)
}

fn workspace_object<'a>(body: &'a Json, what: &str) -> Result<&'a JsonMap, Response> {
    body.as_object()
        .ok_or_else(|| workspace_bad_request("INVALID_BODY", format!("{what}必须是 JSON 对象"), None))
}

fn required_name(value: Option<&Json>, field: &str, label: &str) -> Result<String, Response> {
    let text = value.and_then(Json::as_str).map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return Err(workspace_bad_request(
            "NAME_REQUIRED",
            format!("{label}不能为空"),
            Some(field),
        ));
    }
    if text.chars().count() > 200 {
        return Err(workspace_bad_request(
            "NAME_TOO_LONG",
            format!("{label}不能超过 200 个字符"),
            Some(field),
        ));
    }
    Ok(text.to_string())
}

fn optional_string_field(object: &JsonMap, key: &str, field: &str) -> Result<Option<String>, Response> {
    match object.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(workspace_bad_request(
            "INVALID_FIELD",
            format!("{field} 必须是字符串"),
            Some(field),
        )),
    }
}

fn optional_id_field(object: &JsonMap, key: &str) -> Result<Option<String>, Response> {
    match object.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(text)) => {
            let trimmed = text.trim();
            Ok(if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            })
        }
        Some(_) => Err(workspace_bad_request(
            "INVALID_FIELD",
            format!("{key} 必须是字符串或 null"),
            Some(key),
        )),
    }
}

/// 解析 JSON 文本用于详情输出：空/损坏一律给明确空值（`null`），不崩溃。
fn parse_json_or_null(raw: &str) -> Json {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Json::Null;
    }
    serde_json::from_str::<Json>(trimmed).unwrap_or(Json::Null)
}

fn parse_json_text_or_null(raw: Option<&str>) -> Json {
    raw.map(parse_json_or_null).unwrap_or(Json::Null)
}

fn parse_json_or_default(raw: &str, fallback: Json) -> Json {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return fallback;
    }
    serde_json::from_str::<Json>(trimmed).unwrap_or(fallback)
}

fn is_truthy_param(params: &std::collections::HashMap<String, String>, key: &str) -> bool {
    matches!(
        params.get(key).map(|value| value.trim()),
        Some("true") | Some("1") | Some("yes")
    )
}

// ---------------------------------------------------------------------------
// 接口分组
// ---------------------------------------------------------------------------

fn collection_json(row: &db::RequestCollectionRow) -> Json {
    json!({
        "id": row.id.clone(),
        "name": row.name.clone(),
        "sortOrder": row.sort_order,
        "requestCount": row.request_count,
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
    })
}

async fn request_collections_list() -> Response {
    match db::blocking(|| db::list_request_collections()).await {
        Ok(rows) => AxumJson(json!({
            "collections": rows.iter().map(collection_json).collect::<Vec<_>>()
        }))
        .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_collection_create(AxumJson(body): AxumJson<Json>) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let name = match required_name(object.get("name"), "name", "分组名称") {
        Ok(name) => name,
        Err(response) => return response,
    };
    let id = uuid();
    let now = executor::now_ms();
    match db::blocking(move || db::create_request_collection(&id, &name, now)).await {
        Ok(row) => AxumJson(json!({ "collection": collection_json(&row) })).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_collection_update(
    Path(id): Path<String>,
    AxumJson(body): AxumJson<Json>,
) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let name = match object.get("name") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return workspace_bad_request("NAME_REQUIRED", "分组名称不能为空", Some("name"));
            }
            if trimmed.chars().count() > 200 {
                return workspace_bad_request(
                    "NAME_TOO_LONG",
                    "分组名称不能超过 200 个字符",
                    Some("name"),
                );
            }
            Some(trimmed.to_string())
        }
        Some(_) => {
            return workspace_bad_request("INVALID_FIELD", "分组名称必须是字符串", Some("name"))
        }
    };
    let sort_order = match object.get("sortOrder") {
        None | Some(Json::Null) => None,
        Some(value) => match value.as_i64() {
            Some(order) => Some(order),
            None => {
                return workspace_bad_request(
                    "INVALID_FIELD",
                    "sortOrder 必须是整数",
                    Some("sortOrder"),
                )
            }
        },
    };
    let now = executor::now_ms();
    match db::blocking(move || {
        db::update_request_collection(&id, name.as_deref(), sort_order, now)
    })
    .await
    {
        Ok(Some(row)) => AxumJson(json!({ "collection": collection_json(&row) })).into_response(),
        Ok(None) => workspace_not_found("接口分组不存在"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_collection_delete(Path(id): Path<String>) -> Response {
    let now = executor::now_ms();
    match db::blocking(move || db::delete_request_collection(&id, now)).await {
        Ok(Some(moved)) => {
            AxumJson(json!({ "ok": true, "movedRequests": moved })).into_response()
        }
        Ok(None) => workspace_not_found("接口分组不存在"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

// ---------------------------------------------------------------------------
// 已保存接口
// ---------------------------------------------------------------------------

fn saved_request_summary_json(row: &db::SavedRequestSummaryRow) -> Json {
    json!({
        "id": row.id.clone(),
        "collectionId": row.collection_id.clone(),
        "name": row.name.clone(),
        "notes": row.notes.clone(),
        "method": row.method.clone(),
        "url": row.url.clone(),
        "version": row.version,
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
    })
}

fn saved_request_json(row: &db::SavedRequestRow) -> Json {
    let mut value = saved_request_summary_json(&row.summary);
    if let Some(object) = value.as_object_mut() {
        object.insert("draft".to_string(), parse_json_or_null(&row.draft_json));
    }
    value
}

fn saved_draft_environment_not_found() -> Response {
    workspace_bad_request(
        "ENVIRONMENT_NOT_FOUND",
        "请求草稿引用的环境不存在，请重新选择环境后再保存",
        Some("draft.http.environmentId"),
    )
}

async fn saved_requests_list(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let q = params
        .get("q")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let collection = params
        .get("collectionId")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    match db::blocking(move || db::list_saved_requests(q.as_deref(), collection.as_deref())).await {
        Ok(rows) => AxumJson(json!({
            "items": rows.iter().map(saved_request_summary_json).collect::<Vec<_>>()
        }))
        .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn saved_request_detail(Path(id): Path<String>) -> Response {
    match db::blocking(move || db::get_saved_request(&id)).await {
        Ok(Some(row)) => AxumJson(json!({ "item": saved_request_json(&row) })).into_response(),
        Ok(None) => workspace_not_found("已保存接口不存在"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn saved_request_create(AxumJson(body): AxumJson<Json>) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let name = match required_name(object.get("name"), "name", "接口名称") {
        Ok(name) => name,
        Err(response) => return response,
    };
    let notes = match optional_string_field(object, "notes", "notes") {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return response,
    };
    let collection_id = match optional_id_field(object, "collectionId") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let draft_value = match object.get("draft") {
        Some(value) if !value.is_null() => value,
        _ => {
            return workspace_bad_request("DRAFT_REQUIRED", "请提供请求草稿 draft", Some("draft"))
        }
    };
    let draft = match request_draft::normalize_draft_json(draft_value) {
        Ok(draft) => draft,
        Err(message) => {
            return workspace_bad_request("DRAFT_INVALID", format!("请求草稿无效：{message}"), Some("draft"))
        }
    };
    let draft_json = match serde_json::to_string(&draft) {
        Ok(text) => text,
        Err(error) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("草稿序列化失败：{error}"),
            )
        }
    };
    let method = draft.http.method.clone();
    let url = draft.http.url.clone();
    let id = uuid();
    let now = executor::now_ms();
    let result = db::blocking(move || {
        db::create_saved_request(
            &id,
            collection_id.as_deref(),
            &name,
            &notes,
            &method,
            &url,
            &draft_json,
            now,
        )
    })
    .await;
    match result {
        Ok(db::SavedRequestWriteOutcome::Written(row)) => {
            AxumJson(json!({ "item": saved_request_json(&row) })).into_response()
        }
        Ok(db::SavedRequestWriteOutcome::CollectionNotFound) => workspace_bad_request(
            "COLLECTION_NOT_FOUND",
            "指定的接口分组不存在",
            Some("collectionId"),
        ),
        Ok(db::SavedRequestWriteOutcome::EnvironmentNotFound) => {
            saved_draft_environment_not_found()
        }
        Ok(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "保存接口失败"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn saved_request_update(
    Path(id): Path<String>,
    AxumJson(body): AxumJson<Json>,
) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let version = match object.get("version").and_then(Json::as_i64) {
        Some(version) if version >= 1 => version,
        _ => {
            return workspace_bad_request(
                "VERSION_REQUIRED",
                "更新已保存接口必须提供有效的 version",
                Some("version"),
            )
        }
    };
    let name = match object.get("name") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return workspace_bad_request("NAME_REQUIRED", "接口名称不能为空", Some("name"));
            }
            if trimmed.chars().count() > 200 {
                return workspace_bad_request(
                    "NAME_TOO_LONG",
                    "接口名称不能超过 200 个字符",
                    Some("name"),
                );
            }
            Some(trimmed.to_string())
        }
        Some(_) => {
            return workspace_bad_request("INVALID_FIELD", "接口名称必须是字符串", Some("name"))
        }
    };
    let notes = match optional_string_field(object, "notes", "notes") {
        Ok(value) => value,
        Err(response) => return response,
    };
    // collectionId：未传 = 保持；null / 空串 = 移到未分组；字符串 = 移动。
    let collection_update: Option<Option<String>> = match object.get("collectionId") {
        None => None,
        Some(Json::Null) => Some(None),
        Some(Json::String(text)) => {
            let trimmed = text.trim();
            Some(if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            })
        }
        Some(_) => {
            return workspace_bad_request(
                "INVALID_FIELD",
                "collectionId 必须是字符串或 null",
                Some("collectionId"),
            )
        }
    };
    let draft = match object.get("draft") {
        None | Some(Json::Null) => None,
        Some(value) => match request_draft::normalize_draft_json(value) {
            Ok(draft) => Some(draft),
            Err(message) => {
                return workspace_bad_request(
                    "DRAFT_INVALID",
                    format!("请求草稿无效：{message}"),
                    Some("draft"),
                )
            }
        },
    };
    let (draft_json, draft_method, draft_url) = match &draft {
        Some(draft) => (
            match serde_json::to_string(draft) {
                Ok(text) => Some(text),
                Err(error) => {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("草稿序列化失败：{error}"),
                    )
                }
            },
            Some(draft.http.method.clone()),
            Some(draft.http.url.clone()),
        ),
        None => (None, None, None),
    };
    let now = executor::now_ms();
    let result = db::blocking(move || {
        let update = db::SavedRequestUpdate {
            name: name.as_deref(),
            notes: notes.as_deref(),
            collection_id: collection_update
                .as_ref()
                .map(|value| value.as_deref()),
            draft_json: draft_json.as_deref(),
            method: draft_method.as_deref(),
            url: draft_url.as_deref(),
        };
        db::update_saved_request(&id, version, &update, now)
    })
    .await;
    match result {
        Ok(db::SavedRequestWriteOutcome::Written(row)) => {
            AxumJson(json!({ "item": saved_request_json(&row) })).into_response()
        }
        Ok(db::SavedRequestWriteOutcome::NotFound) => workspace_not_found("已保存接口不存在"),
        Ok(db::SavedRequestWriteOutcome::CollectionNotFound) => workspace_bad_request(
            "COLLECTION_NOT_FOUND",
            "指定的接口分组不存在",
            Some("collectionId"),
        ),
        Ok(db::SavedRequestWriteOutcome::EnvironmentNotFound) => {
            saved_draft_environment_not_found()
        }
        Ok(db::SavedRequestWriteOutcome::VersionConflict(current)) => {
            let current_version = current.summary.version;
            let current_json = saved_request_json(&current);
            (
                StatusCode::CONFLICT,
                AxumJson(json!({
                    "code": "VERSION_CONFLICT",
                    "error": "接口已被其他操作修改，请刷新后重试",
                    "currentVersion": current_version,
                    "current": current_json,
                })),
            )
                .into_response()
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn saved_request_delete(Path(id): Path<String>) -> Response {
    match db::blocking(move || db::delete_saved_request(&id)).await {
        Ok(true) => AxumJson(json!({ "ok": true })).into_response(),
        Ok(false) => workspace_not_found("已保存接口不存在"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

// ---------------------------------------------------------------------------
// 环境
// ---------------------------------------------------------------------------

fn environment_json(row: &db::RequestEnvironmentRow) -> Json {
    json!({
        "id": row.id.clone(),
        "name": row.name.clone(),
        "version": row.version,
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
        "variableCount": row.variable_count,
        "savedRequestCount": row.saved_request_count,
    })
}

async fn request_environments_list() -> Response {
    match db::blocking(|| db::list_request_environments()).await {
        Ok(rows) => AxumJson(json!({
            "environments": rows.iter().map(environment_json).collect::<Vec<_>>()
        }))
        .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_environment_create(AxumJson(body): AxumJson<Json>) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let name = match required_name(object.get("name"), "name", "环境名称") {
        Ok(name) => name,
        Err(response) => return response,
    };
    let id = uuid();
    let now = executor::now_ms();
    match db::blocking(move || db::create_request_environment(&id, &name, now)).await {
        Ok(db::EnvironmentWriteOutcome::Written(row)) => {
            AxumJson(json!({ "environment": environment_json(&row) })).into_response()
        }
        Ok(db::EnvironmentWriteOutcome::NameTaken) => workspace_error(
            StatusCode::CONFLICT,
            "ENVIRONMENT_NAME_TAKEN",
            "已存在同名环境，请换一个名称",
        ),
        Ok(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "创建环境失败"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_environment_update(
    Path(id): Path<String>,
    AxumJson(body): AxumJson<Json>,
) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let name = match object.get("name") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return workspace_bad_request("NAME_REQUIRED", "环境名称不能为空", Some("name"));
            }
            if trimmed.chars().count() > 200 {
                return workspace_bad_request(
                    "NAME_TOO_LONG",
                    "环境名称不能超过 200 个字符",
                    Some("name"),
                );
            }
            Some(trimmed.to_string())
        }
        Some(_) => {
            return workspace_bad_request("INVALID_FIELD", "环境名称必须是字符串", Some("name"))
        }
    };
    let version = match object.get("version") {
        None | Some(Json::Null) => None,
        Some(value) => match value.as_i64() {
            Some(version) if version >= 1 => Some(version),
            _ => {
                return workspace_bad_request(
                    "INVALID_FIELD",
                    "version 必须是正整数",
                    Some("version"),
                )
            }
        },
    };
    let now = executor::now_ms();
    match db::blocking(move || db::update_request_environment(&id, name.as_deref(), version, now))
        .await
    {
        Ok(db::EnvironmentWriteOutcome::Written(row)) => {
            AxumJson(json!({ "environment": environment_json(&row) })).into_response()
        }
        Ok(db::EnvironmentWriteOutcome::NameTaken) => workspace_error(
            StatusCode::CONFLICT,
            "ENVIRONMENT_NAME_TAKEN",
            "已存在同名环境，请换一个名称",
        ),
        Ok(db::EnvironmentWriteOutcome::NotFound) => workspace_not_found("环境不存在"),
        Ok(db::EnvironmentWriteOutcome::VersionConflict(current)) => (
            StatusCode::CONFLICT,
            AxumJson(json!({
                "code": "VERSION_CONFLICT",
                "error": "环境已被其他操作修改，请刷新后重试",
                "currentVersion": current.version,
                "current": environment_json(&current),
            })),
        )
            .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_environment_delete(
    Path(id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let force = is_truthy_param(&params, "force");
    let now = executor::now_ms();
    match db::blocking(move || db::delete_request_environment(&id, force, now)).await {
        Ok(db::EnvironmentDeleteOutcome::Deleted { affected_requests }) => {
            AxumJson(json!({ "ok": true, "affectedRequests": affected_requests })).into_response()
        }
        Ok(db::EnvironmentDeleteOutcome::NotFound) => workspace_not_found("环境不存在"),
        Ok(db::EnvironmentDeleteOutcome::InUse { saved_requests }) => (
            StatusCode::CONFLICT,
            AxumJson(json!({
                "code": "ENVIRONMENT_IN_USE",
                "error": format!("环境仍被 {saved_requests} 个已保存接口引用，请先确认影响或使用 force 强制删除"),
                "references": { "savedRequests": saved_requests },
            })),
        )
            .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

// ---------------------------------------------------------------------------
// 变量
// ---------------------------------------------------------------------------

fn variable_json(row: &db::RequestVariableRow) -> Json {
    json!({
        "id": row.id.clone(),
        "scope": row.scope.clone(),
        "environmentId": row.environment_id.clone(),
        "name": row.name.clone(),
        "value": row.value.clone(),
        "type": row.value_type.clone(),
        "sortOrder": row.sort_order,
    })
}

fn variable_type_of(raw: &str) -> request_draft::VariableType {
    match raw {
        "number" => request_draft::VariableType::Number,
        "boolean" => request_draft::VariableType::Boolean,
        "json" => request_draft::VariableType::Json,
        _ => request_draft::VariableType::String,
    }
}

fn variable_entry_of_row(row: &db::RequestVariableRow) -> request_draft::VariableEntry {
    let environment = row.scope == "environment";
    request_draft::VariableEntry {
        scope: if environment {
            request_draft::VariableScope::Environment
        } else {
            request_draft::VariableScope::Global
        },
        scope_id: if environment {
            row.environment_id.clone()
        } else {
            None
        },
        name: row.name.clone(),
        value: row.value.clone(),
        r#type: variable_type_of(&row.value_type),
    }
}

async fn request_variables_get(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let environment_id = params
        .get("environmentId")
        .or_else(|| params.get("environment_id"))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let result = db::blocking(move || {
        let global = db::list_request_variables("global", None)?;
        let environment = match environment_id.as_deref() {
            Some(id) => db::list_request_variables("environment", Some(id))?,
            None => Vec::new(),
        };
        Ok((global, environment))
    })
    .await;
    match result {
        Ok((global, environment)) => AxumJson(json!({
            "global": global.iter().map(variable_json).collect::<Vec<_>>(),
            "environment": environment.iter().map(variable_json).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_variables_put(AxumJson(body): AxumJson<Json>) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let scope = match object.get("scope").and_then(Json::as_str) {
        Some("global") => "global",
        Some("environment") => "environment",
        _ => {
            return workspace_bad_request(
                "INVALID_SCOPE",
                "scope 只能是 global 或 environment",
                Some("scope"),
            )
        }
    };
    let environment_id = match optional_id_field(object, "environmentId") {
        Ok(value) => value,
        Err(response) => return response,
    };
    if scope == "environment" && environment_id.is_none() {
        return workspace_bad_request(
            "ENVIRONMENT_REQUIRED",
            "保存环境变量必须提供 environmentId",
            Some("environmentId"),
        );
    }
    let Some(items) = object.get("variables").and_then(Json::as_array) else {
        return workspace_bad_request(
            "VARIABLES_REQUIRED",
            "variables 必须是数组",
            Some("variables"),
        );
    };
    let mut inputs: Vec<db::RequestVariableInput> = Vec::with_capacity(items.len());
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let Some(entry) = item.as_object() else {
            return workspace_bad_request(
                "VARIABLE_INVALID",
                format!("variables[{index}] 必须是对象"),
                Some(&format!("variables[{index}]")),
            );
        };
        let name = entry
            .get("name")
            .and_then(Json::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if name.is_empty() {
            return workspace_bad_request(
                "VARIABLE_NAME_REQUIRED",
                format!("variables[{index}].name 不能为空"),
                Some(&format!("variables[{index}].name")),
            );
        }
        if name.chars().count() > 200 {
            return workspace_bad_request(
                "VARIABLE_NAME_TOO_LONG",
                format!("变量名不能超过 200 个字符：{name}"),
                Some(&format!("variables[{index}].name")),
            );
        }
        if !seen.insert(name.to_string()) {
            return workspace_bad_request(
                "VARIABLE_NAME_DUPLICATE",
                format!("同一作用域内变量名重复：{name}"),
                Some(&format!("variables[{index}].name")),
            );
        }
        let value = match entry.get("value") {
            Some(Json::String(text)) => text.clone(),
            None | Some(Json::Null) => String::new(),
            Some(_) => {
                return workspace_bad_request(
                    "VARIABLE_INVALID",
                    format!("variables[{index}].value 必须是字符串"),
                    Some(&format!("variables[{index}].value")),
                )
            }
        };
        let value_type = match entry.get("type") {
            None | Some(Json::Null) => "string".to_string(),
            Some(Json::String(text))
                if matches!(text.as_str(), "string" | "number" | "boolean" | "json") =>
            {
                text.clone()
            }
            Some(_) => {
                return workspace_bad_request(
                    "VARIABLE_TYPE_INVALID",
                    format!("variables[{index}].type 只能是 string / number / boolean / json"),
                    Some(&format!("variables[{index}].type")),
                )
            }
        };
        if let Err(message) = request_draft::variable_value_valid(name, &value, &value_type) {
            return workspace_bad_request(
                "VARIABLE_INVALID",
                format!("变量 {name} 无效：{message}"),
                Some(&format!("variables[{index}].value")),
            );
        }
        let id = entry
            .get("id")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        inputs.push(db::RequestVariableInput {
            id,
            name: name.to_string(),
            value,
            value_type,
        });
    }
    let environment_for_db = if scope == "environment" {
        environment_id.clone()
    } else {
        None
    };
    let now = executor::now_ms();
    let result = db::blocking(move || {
        if let Some(env_id) = environment_for_db.as_deref() {
            if db::get_request_environment(env_id)?.is_none() {
                return Err(db::DbError(db::ENVIRONMENT_NOT_FOUND_ERROR.to_string()));
            }
        }
        db::replace_request_variables(
            scope,
            environment_for_db.as_deref(),
            &inputs,
            now,
            &uuid,
        )
    })
    .await;
    match result {
        Ok(rows) => AxumJson(json!({
            "variables": rows.iter().map(variable_json).collect::<Vec<_>>()
        }))
        .into_response(),
        Err(error) if error.0 == db::ENVIRONMENT_NOT_FOUND_ERROR => workspace_bad_request(
            "ENVIRONMENT_NOT_FOUND",
            "指定的环境不存在",
            Some("environmentId"),
        ),
        Err(error) if error.0.contains("UNIQUE constraint") => workspace_bad_request(
            "VARIABLE_NAME_DUPLICATE",
            "同一作用域内变量名不能重复",
            Some("variables"),
        ),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

// ---------------------------------------------------------------------------
// 解析 / 预览 / 任务草稿
// ---------------------------------------------------------------------------

async fn request_parse(AxumJson(body): AxumJson<Json>) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let curl = match object.get("curl") {
        Some(Json::String(text)) => text.clone(),
        _ => return workspace_bad_request("CURL_REQUIRED", "请提供 curl 字符串", Some("curl")),
    };
    let parsed = request_draft::parse_curl_to_draft(&curl);
    match serde_json::to_value(&parsed) {
        Ok(value) => AxumJson(value).into_response(),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("解析结果序列化失败：{error}"),
        ),
    }
}

fn preview_issue_json(code: &str, field: &str, message: &str) -> Json {
    json!({
        "code": code,
        "field": field,
        "message": message,
        "hint": Json::Null,
        "rowId": Json::Null,
    })
}

fn preview_failure_json(errors: Vec<Json>) -> Json {
    json!({
        "ok": false,
        "main": Json::Null,
        "precheck": Json::Null,
        "notify": Json::Null,
        "variables": [],
        "warnings": [],
        "errors": errors,
        "variableSnapshot": {
            "environmentId": Json::Null,
            "environmentName": Json::Null,
            "entries": [],
            "takenAt": executor::now_ms(),
        },
    })
}

/// 当前变量上下文：全局 + 草稿引用的当前环境 + 草稿请求级变量（request 优先级最高）。
async fn load_current_variable_context(
    draft: &request_draft::RequestDraft,
) -> Result<request_draft::VariableContext, db::DbError> {
    let environment_id = draft
        .http
        .environment_id
        .clone()
        .filter(|id| !id.trim().is_empty());
    let lookup = environment_id.clone();
    let (global_rows, environment_rows, environment_name) = db::blocking(move || {
        let global = db::list_request_variables("global", None)?;
        let (environment, name) = match lookup.as_deref() {
            Some(id) => (
                db::list_request_variables("environment", Some(id))?,
                db::get_request_environment(id)?.map(|environment| environment.name),
            ),
            None => (Vec::new(), None),
        };
        Ok((global, environment, name))
    })
    .await?;
    let global = global_rows.iter().map(variable_entry_of_row).collect();
    let environment = environment_rows.iter().map(variable_entry_of_row).collect();
    let request = draft
        .http
        .variables
        .iter()
        .filter(|variable| variable.enabled)
        .map(|variable| request_draft::VariableEntry {
            scope: request_draft::VariableScope::Request,
            scope_id: None,
            name: variable.name.clone(),
            value: variable.value.clone(),
            r#type: variable.r#type.clone(),
        })
        .collect();
    Ok(request_draft::VariableContext {
        global,
        environment,
        request,
        environment_id,
        environment_name,
        snapshot: None,
    })
}

/// 快照回放上下文：只用 snapshot.entries 解析，不读取当前库内变量。
fn snapshot_variable_context(
    draft: &request_draft::RequestDraft,
    snapshot: request_draft::VariableSnapshot,
) -> request_draft::VariableContext {
    let environment_id = snapshot
        .environment_id
        .clone()
        .or_else(|| draft.http.environment_id.clone());
    let environment_name = snapshot.environment_name.clone();
    request_draft::VariableContext {
        global: Vec::new(),
        environment: Vec::new(),
        request: Vec::new(),
        environment_id,
        environment_name,
        snapshot: Some(snapshot),
    }
}

async fn request_preview(AxumJson(body): AxumJson<Json>) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let Some(draft_value) = object.get("draft") else {
        return workspace_bad_request("DRAFT_REQUIRED", "请提供请求草稿 draft", Some("draft"));
    };
    if !draft_value.is_object() && draft_value.as_str().is_none() {
        return workspace_bad_request("DRAFT_INVALID", "draft 必须是对象", Some("draft"));
    }
    let draft = match request_draft::normalize_draft_json(draft_value) {
        Ok(draft) => draft,
        Err(message) => {
            return AxumJson(preview_failure_json(vec![preview_issue_json(
                "DRAFT_INVALID",
                "draft",
                &format!("请求草稿无效：{message}"),
            )]))
            .into_response()
        }
    };
    let mode = object
        .get("variableMode")
        .and_then(Json::as_str)
        .unwrap_or("current");
    let context = match mode {
        "current" => match load_current_variable_context(&draft).await {
            Ok(context) => context,
            Err(error) => {
                return AxumJson(preview_failure_json(vec![preview_issue_json(
                    "VARIABLES_UNAVAILABLE",
                    "variableMode",
                    &format!("读取变量失败：{}", error.0),
                )]))
                .into_response()
            }
        },
        "snapshot" => {
            let Some(snapshot_value) = object.get("variableSnapshot") else {
                return AxumJson(preview_failure_json(vec![preview_issue_json(
                    "VARIABLE_SNAPSHOT_REQUIRED",
                    "variableSnapshot",
                    "变量快照模式必须提供 variableSnapshot",
                )]))
                .into_response();
            };
            match serde_json::from_value::<request_draft::VariableSnapshot>(snapshot_value.clone()) {
                Ok(snapshot) => snapshot_variable_context(&draft, snapshot),
                Err(error) => {
                    return AxumJson(preview_failure_json(vec![preview_issue_json(
                        "VARIABLE_SNAPSHOT_INVALID",
                        "variableSnapshot",
                        &format!("变量快照无效：{error}"),
                    )]))
                    .into_response()
                }
            }
        }
        other => {
            return AxumJson(preview_failure_json(vec![preview_issue_json(
                "INVALID_VARIABLE_MODE",
                "variableMode",
                &format!("variableMode 只能是 current 或 snapshot，收到 {other}"),
            )]))
            .into_response()
        }
    };
    let preview = request_draft::preview_draft(&draft, &context);
    match serde_json::to_value(&preview) {
        Ok(value) => AxumJson(value).into_response(),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("预览结果序列化失败：{error}"),
        ),
    }
}

async fn request_task_draft(Path(task_id): Path<String>) -> Response {
    match db::blocking(move || db::get_task(&task_id)).await {
        Ok(Some(task)) => {
            let draft = request_draft::task_request_draft(&task);
            let warnings = request_draft::task_draft_warnings(&task);
            AxumJson(json!({
                "draft": &draft,
                "warnings": &warnings,
                "task": {
                    "id": &task.id,
                    "name": &task.name,
                    "updated_at": task.updated_at,
                    "updatedAt": task.updated_at,
                },
            }))
            .into_response()
        }
        Ok(None) => workspace_not_found("任务不存在"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

// ---------------------------------------------------------------------------
// 调试历史：列表 / 详情 / 置顶 / 删除 / 清理
// ---------------------------------------------------------------------------

fn history_summary_json(row: &db::RequestHistorySummaryRow) -> Json {
    json!({
        "id": row.id.clone(),
        "attemptId": row.attempt_id.clone(),
        "createdAt": row.created_at,
        "finishedAt": row.finished_at,
        "source": row.source.clone(),
        "taskId": row.task_id.clone(),
        "savedRequestId": row.saved_request_id.clone(),
        "name": row.name.clone(),
        "method": row.method.clone(),
        "url": row.url.clone(),
        "status": row.status,
        "durationMs": row.duration_ms,
        "sent": row.sent != 0,
        "matched": row.matched.map(|value| value != 0),
        "skipped": row.skipped != 0,
        "outcome": row.outcome.clone(),
        "error": row.error.clone(),
        "pinnedAt": row.pinned_at,
        "truncated": row.truncated != 0,
        "bodyBytes": row.body_bytes,
    })
}

fn history_detail_json(row: &db::RequestHistoryDetailRow) -> Json {
    let mut value = history_summary_json(&row.summary);
    if let Some(object) = value.as_object_mut() {
        object.insert("draft".to_string(), parse_json_or_null(&row.draft_json));
        object.insert(
            "variableSnapshot".to_string(),
            parse_json_or_null(&row.variable_snapshot_json),
        );
        object.insert("resolved".to_string(), parse_json_or_null(&row.resolved_json));
        object.insert("summary".to_string(), parse_json_or_null(&row.summary_json));
        object.insert("steps".to_string(), parse_json_or_null(&row.steps_json));
        object.insert(
            "responseBody".to_string(),
            row.response_body.clone().map(Json::String).unwrap_or(Json::Null),
        );
        object.insert(
            "responseHeaders".to_string(),
            parse_json_text_or_null(row.response_headers_json.as_deref()),
        );
        object.insert(
            "requestHeaders".to_string(),
            parse_json_text_or_null(row.request_headers_json.as_deref()),
        );
        object.insert(
            "requestBody".to_string(),
            row.request_body.clone().map(Json::String).unwrap_or(Json::Null),
        );
    }
    value
}

fn query_text(
    params: &std::collections::HashMap<String, String>,
    key: &str,
) -> Option<String> {
    params
        .get(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn query_int(
    params: &std::collections::HashMap<String, String>,
    key: &str,
) -> Result<Option<i64>, String> {
    match query_text(params, key) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<i64>()
            .map(Some)
            .map_err(|_| format!("{key} 必须是整数")),
    }
}

fn parse_history_query(
    params: &std::collections::HashMap<String, String>,
) -> Result<db::RequestHistoryQuery, String> {
    // 页码上限 1_000_000：防止极端值让 offset 溢出或拖垮查询（0/负数同样 400）。
    let page = match query_int(params, "page")? {
        None => 1,
        Some(page) if (1..=1_000_000).contains(&page) => page,
        Some(_) => return Err("page 必须在 1–1000000 之间".to_string()),
    };
    let page_size = match params.get("pageSize").or_else(|| params.get("page_size")) {
        None => 20,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                20
            } else {
                trimmed
                    .parse::<i64>()
                    .map_err(|_| "pageSize 必须是正整数".to_string())?
                    .clamp(1, 100)
            }
        }
    };
    let from = query_int(params, "from")?;
    let to = query_int(params, "to")?;
    if from.is_some_and(|value| value < 0) || to.is_some_and(|value| value < 0) {
        return Err("from / to 不能是负数".to_string());
    }
    if let (Some(from), Some(to)) = (from, to) {
        if from > to {
            return Err("from 不能晚于 to".to_string());
        }
    }
    let sort = query_text(params, "sort");
    if let Some(sort) = sort.as_deref() {
        if sort != "time" && sort != "pinned" {
            return Err("sort 只能是 time 或 pinned".to_string());
        }
    }
    let pinned_only = matches!(
        query_text(params, "pinned").as_deref(),
        Some("true") | Some("1")
    );
    let outcome = query_text(params, "outcome").or_else(|| query_text(params, "status"));
    Ok(db::RequestHistoryQuery {
        page,
        page_size,
        q: query_text(params, "q"),
        method: query_text(params, "method"),
        task_id: query_text(params, "taskId").or_else(|| query_text(params, "task_id")),
        saved_request_id: query_text(params, "savedRequestId")
            .or_else(|| query_text(params, "saved_request_id")),
        source: query_text(params, "source"),
        outcome,
        pinned_only,
        sort,
        from,
        to,
    })
}

async fn request_history_page(
    params: std::collections::HashMap<String, String>,
    force_task_id: Option<String>,
) -> Response {
    let mut query = match parse_history_query(&params) {
        Ok(query) => query,
        Err(message) => return workspace_bad_request("INVALID_QUERY", message, None),
    };
    if let Some(task_id) = force_task_id {
        query.task_id = Some(task_id);
    }
    match db::blocking(move || db::list_request_history(&query)).await {
        Ok(page) => AxumJson(json!({
            "items": page.items.iter().map(history_summary_json).collect::<Vec<_>>(),
            "total": page.total,
            "page": page.page,
            "pageSize": page.page_size,
            "hasMore": page.has_more,
        }))
        .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_history_list(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    request_history_page(params, None).await
}

async fn task_request_history(
    Path(id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    request_history_page(params, Some(id)).await
}

async fn request_history_detail(Path(id): Path<String>) -> Response {
    match db::blocking(move || db::get_request_history(&id)).await {
        Ok(Some(row)) => AxumJson(json!({ "item": history_detail_json(&row) })).into_response(),
        Ok(None) => workspace_not_found("调试历史不存在"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_history_patch(
    Path(id): Path<String>,
    AxumJson(body): AxumJson<Json>,
) -> Response {
    let object = match workspace_object(&body, "请求体") {
        Ok(object) => object,
        Err(response) => return response,
    };
    let Some(pinned) = object.get("pinned").and_then(Json::as_bool) else {
        return workspace_bad_request("PINNED_REQUIRED", "pinned 必须是布尔值", Some("pinned"));
    };
    let now = executor::now_ms();
    match db::blocking(move || db::set_request_history_pinned(&id, pinned, now)).await {
        Ok(Some(row)) => AxumJson(json!({ "item": history_summary_json(&row) })).into_response(),
        Ok(None) => workspace_not_found("调试历史不存在"),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_history_delete(
    Path(id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let confirm = is_truthy_param(&params, "confirm_pinned")
        || is_truthy_param(&params, "confirmPinned");
    match db::blocking(move || db::delete_request_history(&id, confirm)).await {
        Ok(db::HistoryDeleteOutcome::Deleted) => {
            AxumJson(json!({ "ok": true })).into_response()
        }
        Ok(db::HistoryDeleteOutcome::NotFound) => workspace_not_found("调试历史不存在"),
        Ok(db::HistoryDeleteOutcome::Pending) => workspace_error(
            StatusCode::CONFLICT,
            "ATTEMPT_IN_PROGRESS",
            "该调试历史仍在发送中，不能删除；请等待本次试跑结束后再操作",
        ),
        Ok(db::HistoryDeleteOutcome::PinnedConfirmRequired) => workspace_error(
            StatusCode::CONFLICT,
            "PINNED_CONFIRM_REQUIRED",
            "该调试历史已置顶，删除前需要显式确认（confirm_pinned=true）",
        ),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

fn cleanup_optional_timestamp(object: &JsonMap, key: &str) -> Result<Option<i64>, String> {
    match object.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(value) => match value.as_i64() {
            Some(timestamp) if timestamp >= 0 => Ok(Some(timestamp)),
            _ => Err(format!("{key} 必须是毫秒时间戳")),
        },
    }
}

fn cleanup_optional_text(object: &JsonMap, key: &str) -> Result<Option<String>, String> {
    match object.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(text)) => {
            let trimmed = text.trim();
            Ok(if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            })
        }
        Some(_) => Err(format!("{key} 必须是字符串")),
    }
}

fn cleanup_optional_bool(object: &JsonMap, key: &str) -> Result<bool, String> {
    match object.get(key) {
        None | Some(Json::Null) => Ok(false),
        Some(Json::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("{key} 必须是布尔值")),
    }
}

/// 解析清理范围并解析成统一口径（before=None 表示不限时间）。
/// 优先级：显式 before > all:true > keepDays（缺省 180 天）。
fn parse_cleanup_scope(body: &Json, now: i64) -> Result<(db::RequestHistoryCleanupScope, Json), String> {
    let object = body
        .as_object()
        .ok_or_else(|| "请求体必须是 JSON 对象".to_string())?;
    let before = cleanup_optional_timestamp(object, "before")?;
    let keep_days = match object.get("keepDays") {
        None | Some(Json::Null) => None,
        Some(value) => match value.as_i64() {
            Some(days) if (0..=36_500).contains(&days) => Some(days),
            _ => return Err("keepDays 必须是 0–36500 的整数".to_string()),
        },
    };
    let all = cleanup_optional_bool(object, "all")?;
    let include_pinned = cleanup_optional_bool(object, "includePinned")?;
    let source = cleanup_optional_text(object, "source")?;
    let task_id = cleanup_optional_text(object, "taskId")?;
    let saved_request_id = cleanup_optional_text(object, "savedRequestId")?;
    let resolved_before = if before.is_some() {
        before
    } else if all {
        None
    } else {
        let days = keep_days.unwrap_or(REQUEST_HISTORY_DEFAULT_KEEP_DAYS);
        Some(now - days * DAY_MS)
    };
    // 回显「生效的保留天数」：未显式给 before、也不是 all 时，缺省回显 180；
    // before / all 场景保留调用方传入的 keepDays（可为 null）。
    let effective_keep_days = if before.is_some() || all {
        keep_days
    } else {
        Some(keep_days.unwrap_or(REQUEST_HISTORY_DEFAULT_KEEP_DAYS))
    };
    let scope_json = json!({
        "keepDays": effective_keep_days,
        "before": resolved_before,
        "all": all,
        "source": source,
        "taskId": task_id,
        "savedRequestId": saved_request_id,
        "includePinned": include_pinned,
    });
    Ok((
        db::RequestHistoryCleanupScope {
            before: resolved_before,
            source,
            task_id,
            saved_request_id,
            include_pinned,
        },
        scope_json,
    ))
}

async fn request_history_cleanup_preview(AxumJson(body): AxumJson<Json>) -> Response {
    let now = executor::now_ms();
    let (scope, scope_json) = match parse_cleanup_scope(&body, now) {
        Ok(value) => value,
        Err(message) => return workspace_bad_request("INVALID_CLEANUP_SCOPE", message, None),
    };
    match db::blocking(move || db::preview_request_history_cleanup(&scope)).await {
        Ok(preview) => AxumJson(json!({
            "count": preview.count,
            "bytes": preview.bytes,
            "pinnedExcluded": preview.pinned_excluded,
            "oldestCreatedAt": preview.oldest_created_at,
            "newestCreatedAt": preview.newest_created_at,
            "scope": scope_json,
        }))
        .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

async fn request_history_cleanup(AxumJson(body): AxumJson<Json>) -> Response {
    let now = executor::now_ms();
    let (scope, _scope_json) = match parse_cleanup_scope(&body, now) {
        Ok(value) => value,
        Err(message) => return workspace_bad_request("INVALID_CLEANUP_SCOPE", message, None),
    };
    match db::blocking(move || db::cleanup_request_history(&scope)).await {
        Ok(result) => AxumJson(json!({
            "deleted": result.deleted,
            "bytes": result.bytes,
            "pinnedExcluded": result.pinned_excluded,
        }))
        .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.0),
    }
}

// ---------------------------------------------------------------------------
// /api/test/run 草稿模式：幂等 attemptId、固定 ResolvedRequest、独立历史与 debug 限额
// ---------------------------------------------------------------------------

enum TaskUpdateResult {
    Updated(Json),
    NotFound,
    Conflict(Json),
}

enum DraftPlaceholderState {
    Inserted,
    ExistingFinished(db::RequestHistoryDetailRow),
    ExistingPending,
    Failed(String),
}

fn validation_failure_result(message: &str) -> TestBenchResult {
    TestBenchResult {
        steps: vec![TestStep {
            key: "parse".to_string(),
            title: "解析请求".to_string(),
            status: "fail".to_string(),
            detail: message.to_string(),
            duration_ms: Some(0),
            request: None,
            response: None,
        }],
        summary: TestBenchSummary {
            matched: false,
            skipped: false,
            status: None,
            error: Some(message.to_string()),
            total_ms: 0,
            ..Default::default()
        },
    }
}

fn history_default_snapshot() -> request_draft::VariableSnapshot {
    request_draft::VariableSnapshot {
        environment_id: None,
        environment_name: None,
        entries: Vec::new(),
        taken_at: executor::now_ms(),
    }
}

fn duplicate_history_response(detail: &db::RequestHistoryDetailRow) -> Response {
    let default_steps = json!([]);
    let default_summary =
        serde_json::to_value(TestBenchSummary::default()).unwrap_or_else(|_| json!({}));
    let steps = parse_json_or_default(&detail.steps_json, default_steps);
    let steps = if steps.is_array() { steps } else { json!([]) };
    let summary = parse_json_or_default(&detail.summary_json, default_summary.clone());
    let summary = if summary.is_object() {
        summary
    } else {
        default_summary
    };
    AxumJson(json!({
        "result": { "steps": steps, "summary": summary },
        "test_run_id": Json::Null,
        "history_id": detail.summary.id.clone(),
        "history_saved": true,
        "duplicate": true,
        "sent": detail.summary.sent != 0,
    }))
    .into_response()
}

/// 已存在的 attempt 记录不能被当作「可重复返回的已完成结果」时（中断/结果缺失）：
/// 返回 409 `ATTEMPT_INTERRUPTED`，明确要求用新的 attemptId；绝不自动重发。
fn unresolved_attempt_response(detail: &db::RequestHistoryDetailRow, error: &str) -> Response {
    (
        StatusCode::CONFLICT,
        AxumJson(json!({
            "code": "ATTEMPT_INTERRUPTED",
            "error": error,
            "history_id": detail.summary.id.clone(),
            "attemptId": detail.summary.attempt_id.clone(),
            "outcome": detail.summary.outcome.clone(),
            "sent": detail.summary.sent != 0,
        })),
    )
        .into_response()
}

async fn test_bench_run_draft(body: Json) -> Response {
    let Some(object) = body.as_object() else {
        return bad_request("请求体必须是 JSON 对象");
    };
    let attempt_id = match object
        .get("attemptId")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => value.to_string(),
        None => {
            return workspace_bad_request(
                "INVALID_ATTEMPT_ID",
                "草稿试跑必须提供非空的 attemptId",
                Some("attemptId"),
            )
        }
    };
    let source = object
        .get("source")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|value| WORKSPACE_SOURCES.contains(value))
        .unwrap_or("debug")
        .to_string();
    let name = object
        .get("name")
        .and_then(Json::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let task_id = object
        .get("taskId")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let saved_request_id = object
        .get("savedRequestId")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let send_notify = object
        .get("sendNotify")
        .and_then(Json::as_bool)
        .unwrap_or(false);

    let raw_draft = object.get("draft").cloned().unwrap_or(Json::Null);
    let normalized = request_draft::normalize_draft_json(&raw_draft).ok();
    let raw_draft_json = serde_json::to_string(&raw_draft).unwrap_or_else(|_| "null".to_string());
    let initial_draft_json = match &normalized {
        Some(draft) => serde_json::to_string(draft).unwrap_or_else(|_| raw_draft_json.clone()),
        None => raw_draft_json.clone(),
    };
    let initial_method = normalized
        .as_ref()
        .map(|draft| draft.http.method.clone())
        .unwrap_or_default();
    let initial_url = normalized
        .as_ref()
        .map(|draft| draft.http.url.clone())
        .unwrap_or_default();
    let pending_id = uuid();
    let now = executor::now_ms();

    // 1) 先按 attemptId 幂等占位：并发/重放同一 ID 不会重复发送。
    let pending = db::RequestHistoryPending {
        id: pending_id.clone(),
        attempt_id: attempt_id.clone(),
        created_at: now,
        source: source.clone(),
        task_id: task_id.clone(),
        saved_request_id: saved_request_id.clone(),
        name: name.clone(),
        method: initial_method.clone(),
        url: initial_url.clone(),
        draft_json: initial_draft_json.clone(),
        variable_snapshot_json: "{}".to_string(),
    };
    let lookup_attempt = attempt_id.clone();
    let state = match db::blocking(move || -> Result<DraftPlaceholderState, db::DbError> {
        match db::insert_request_history_pending(&pending)? {
            db::RequestHistoryInsertOutcome::Inserted => Ok(DraftPlaceholderState::Inserted),
            db::RequestHistoryInsertOutcome::Existing => {
                match db::get_request_history_by_attempt(&lookup_attempt)? {
                    Some(detail) if detail.summary.finished_at.is_some() => {
                        Ok(DraftPlaceholderState::ExistingFinished(detail))
                    }
                    Some(_) => Ok(DraftPlaceholderState::ExistingPending),
                    None => Ok(DraftPlaceholderState::Failed(
                        "调试历史占位冲突且未找到已有记录".to_string(),
                    )),
                }
            }
        }
    })
    .await
    {
        Ok(state) => state,
        Err(error) => DraftPlaceholderState::Failed(error.0),
    };
    let mut history_present = true;
    let mut history_error: Option<String> = None;
    match state {
        DraftPlaceholderState::ExistingFinished(detail) => {
            let summary = parse_json_or_default(&detail.summary_json, Json::Null);
            let interrupted = detail.summary.outcome == "interrupted";
            let summary_missing = !summary.is_object()
                || summary
                    .as_object()
                    .map(|object| object.is_empty())
                    .unwrap_or(true);
            if interrupted || summary_missing {
                let message = if interrupted {
                    "该 attemptId 上次执行被中断，结果未知；不会自动补发，请使用新的 attemptId 重试"
                } else {
                    "该 attemptId 的历史结果缺失，无法复用；不会自动补发，请使用新的 attemptId 重试"
                };
                return unresolved_attempt_response(&detail, message);
            }
            return duplicate_history_response(&detail);
        }
        DraftPlaceholderState::ExistingPending => {
            return workspace_error(
                StatusCode::CONFLICT,
                "ATTEMPT_IN_PROGRESS",
                "该 attemptId 正在发送中，请勿重复提交",
            )
        }
        DraftPlaceholderState::Inserted => {}
        DraftPlaceholderState::Failed(message) => {
            tracing::error!("调试历史占位失败（仍继续本次发送，不会自动重试）: {message}");
            history_present = false;
            history_error = Some(format!("保存调试历史失败：{message}"));
        }
    }

    // 2) 解析/校验草稿并加载变量上下文；任何校验失败都形成失败结果并留档（sent=false）。
    let result: Option<TestBenchResult>;
    let mut variable_snapshot = history_default_snapshot();
    let mut resolved_json = json!({
        "main": Json::Null,
        "precheck": Json::Null,
        "notify": Json::Null,
        "warnings": [],
        "errors": [],
        "variables": [],
    });
    let mut main_method = initial_method.clone();
    let mut main_url = initial_url.clone();
    let mut sent = false;

    match normalized.as_ref() {
        None => {
            let message = match request_draft::normalize_draft_json(&raw_draft) {
                Err(message) => message,
                Ok(_) => "请求草稿无效".to_string(),
            };
            result = Some(validation_failure_result(&format!("请求草稿无效：{message}")));
        }
        Some(draft) => {
            let mode = object
                .get("variableMode")
                .and_then(Json::as_str)
                .unwrap_or("current");
            let context: Result<request_draft::VariableContext, String> = match mode {
                "current" => load_current_variable_context(draft)
                    .await
                    .map_err(|error| format!("读取变量失败：{}", error.0)),
                "snapshot" => match object.get("variableSnapshot") {
                    Some(value) => {
                        serde_json::from_value::<request_draft::VariableSnapshot>(value.clone())
                            .map(|snapshot| snapshot_variable_context(draft, snapshot))
                            .map_err(|error| format!("变量快照无效：{error}"))
                    }
                    None => Err("变量快照模式必须提供 variableSnapshot".to_string()),
                },
                other => Err(format!(
                    "variableMode 只能是 current 或 snapshot，收到 {other}"
                )),
            };
            match context {
                Err(message) => {
                    result = Some(validation_failure_result(&message));
                }
                Ok(context) => {
                    let preview = request_draft::preview_draft(draft, &context);
                    variable_snapshot = preview.variable_snapshot.clone();
                    resolved_json = json!({
                        "main": &preview.main,
                        "precheck": &preview.precheck,
                        "notify": &preview.notify,
                        "warnings": &preview.warnings,
                        "errors": &preview.errors,
                        "variables": &preview.variables,
                    });
                    if let Some(main) = preview.main.as_ref() {
                        main_method = main.method.clone();
                        main_url = main.url.clone();
                    }
                    if !preview.ok || preview.main.is_none() {
                        let message = if preview.errors.is_empty() {
                            "请求草稿校验失败".to_string()
                        } else {
                            preview
                                .errors
                                .iter()
                                .map(|issue| {
                                    if issue.field.trim().is_empty() {
                                        issue.message.clone()
                                    } else {
                                        format!("{}：{}", issue.field, issue.message)
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join("；")
                        };
                        result = Some(validation_failure_result(&message));
                    } else {
                        let main = preview.main.as_ref().expect("preview.ok 且 main 存在");
                        let main_spec = request_draft::resolved_to_spec(main);
                        let precheck_spec = if draft.precheck_enabled {
                            preview.precheck.as_ref().map(request_draft::resolved_to_spec)
                        } else {
                            None
                        };
                        let notify_spec = if draft.notify_enabled {
                            preview.notify.as_ref().map(request_draft::resolved_to_spec)
                        } else {
                            None
                        };
                        let conditions = &draft.conditions;
                        // 普通调试默认不执行条件：precheckEnabled=false 时连条件字段都不传，
                        // 避免未启用的条件（如示例/旧周几值）影响本次试跑。
                        let conditions_active = draft.precheck_enabled;
                        let bench_input = json!({
                            "precheck_enabled": conditions_active,
                            "precheck_weekdays": if conditions_active { conditions.weekdays.clone() } else { Vec::<i64>::new() },
                            "precheck_time_start": if conditions_active { conditions.time_start.clone() } else { String::new() },
                            "precheck_time_end": if conditions_active { conditions.time_end.clone() } else { String::new() },
                            "precheck_require_ac": conditions_active && conditions.require_ac,
                            "precheck_require_network": conditions_active && conditions.require_network,
                            "precheck_ip_pattern": if conditions_active { conditions.ip_pattern.clone() } else { String::new() },
                            "precheck_day_type": if conditions_active { conditions.day_type.clone() } else { String::new() },
                            "precheck_expect_status": if conditions_active { conditions.expect_status.clone() } else { String::new() },
                            "precheck_expr": if conditions_active { conditions.expr.clone() } else { String::new() },
                            "expect_status": draft.expect_status.clone(),
                            "expect_body": draft.expect_body.clone(),
                            "expect_expr": draft.expect_expr.clone(),
                            "notify_enabled": draft.notify_enabled,
                            "send_notify": draft.notify_enabled && send_notify,
                        });
                        let debug_limit = get_active_config().debug_body_limit_bytes;
                        let resolved = ResolvedBenchRequests {
                            main: main_spec,
                            precheck: precheck_spec,
                            notify: notify_spec,
                        };
                        let attempt_result =
                            run_test_bench_resolved(&bench_input, &resolved, debug_limit).await;
                        sent = attempt_result
                            .steps
                            .iter()
                            .any(|step| step.key == "main" && step.response.is_some());
                        result = Some(attempt_result);
                    }
                }
            }
        }
    }
    let result = result.unwrap_or_else(|| validation_failure_result("请求草稿校验失败"));

    // 3) 整理本次结果并写入同一条历史（失败也不回滚已发请求、不自动重发）。
    let main_step = result.steps.iter().find(|step| step.key == "main");
    let main_response = main_step.and_then(|step| step.response.as_ref());
    let status = main_response.and_then(|response| response.status);
    let response_body = main_response.map(|response| response.body.clone());
    let truncated = main_response.map(|response| response.truncated).unwrap_or(false);
    let response_headers_json = main_response
        .and_then(|response| response.headers.as_ref())
        .and_then(|headers| serde_json::to_string(headers).ok());
    let request_headers_json = main_step
        .and_then(|step| step.request.as_ref())
        .and_then(|request| serde_json::to_string(&request.headers).ok());
    let request_body = main_step
        .and_then(|step| step.request.as_ref())
        .and_then(|request| request.body.clone());
    let body_bytes = response_body
        .as_ref()
        .map(|body| body.len() as i64)
        .unwrap_or(0);
    let outcome = if result.summary.skipped {
        "skipped"
    } else if result.summary.matched {
        "success"
    } else if result.summary.error.is_none() && result.summary.status.is_some() {
        "condition_miss"
    } else {
        "failed"
    };
    let summary_json = serde_json::to_string(&result.summary).unwrap_or_else(|_| "{}".to_string());
    let steps_json = serde_json::to_string(&result.steps).unwrap_or_else(|_| "[]".to_string());
    let steps_bytes = steps_json.len() as i64;
    let draft_json = match normalized.as_ref() {
        Some(draft) => serde_json::to_string(draft).unwrap_or_else(|_| initial_draft_json.clone()),
        None => initial_draft_json.clone(),
    };
    let variable_snapshot_json =
        serde_json::to_string(&variable_snapshot).unwrap_or_else(|_| "{}".to_string());
    let resolved_text = serde_json::to_string(&resolved_json).unwrap_or_else(|_| "{}".to_string());
    let finish = db::RequestHistoryFinish {
        finished_at: executor::now_ms(),
        method: main_method,
        url: main_url,
        status,
        duration_ms: Some(result.summary.total_ms),
        sent,
        matched: Some(result.summary.matched),
        skipped: result.summary.skipped,
        outcome: outcome.to_string(),
        error: result.summary.error.clone(),
        draft_json,
        variable_snapshot_json,
        resolved_json: resolved_text,
        summary_json,
        steps_json,
        response_body,
        response_headers_json,
        request_headers_json,
        request_body,
        truncated,
        body_bytes,
        steps_bytes,
    };

    let mut history_saved = false;
    if history_present {
        let finish_id = pending_id.clone();
        match db::blocking(move || db::finish_request_history(&finish_id, &finish)).await {
            Ok(true) => history_saved = true,
            Ok(false) => {
                history_error = Some("调试历史记录不存在或已被清理，结果未保存".to_string());
            }
            Err(error) => {
                tracing::error!("保存调试历史失败（不自动重发请求）: {error}");
                history_error = Some(format!("保存调试历史失败：{}", error.0));
            }
        }
    }
    let history_id = if history_present {
        pending_id.clone()
    } else {
        String::new()
    };
    AxumJson(json!({
        "result": result,
        "test_run_id": Json::Null,
        "history_id": history_id,
        "history_saved": history_saved,
        "history_error": history_error,
        "sent": sent,
    }))
    .into_response()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) static TEST_CONFIG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    static LIFECYCLE_READY: Mutex<Option<tokio::sync::oneshot::Sender<()>>> = Mutex::new(None);
    static LIFECYCLE_RELEASE: Mutex<Option<tokio::sync::oneshot::Receiver<()>>> = Mutex::new(None);

    fn arm_lifecycle_gate() -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *LIFECYCLE_READY.lock().expect("lifecycle ready") = Some(ready_tx);
        *LIFECYCLE_RELEASE.lock().expect("lifecycle release") = Some(release_rx);
        (ready_rx, release_tx)
    }

    pub(crate) async fn lifecycle_test_gate() {
        let release = LIFECYCLE_RELEASE.lock().expect("lifecycle release").take();
        if let Some(release) = release {
            let ready = LIFECYCLE_READY.lock().expect("lifecycle ready").take();
            if let Some(ready) = ready {
                let _ = ready.send(());
            }
            let _ = release.await;
        }
    }

    async fn test_server() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let router = Router::new()
            // 普通写路由（非转换收尾路由）：读许可仍由请求侧在中间件里持有。
            .route("/api/settings", post(|| async { StatusCode::OK }))
            .route("/api/backup/restore", post(|| async { StatusCode::OK }))
            .layer(middleware::from_fn(local_boundary_middleware));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (address, server)
    }

    async fn test_request(address: std::net::SocketAddr, method: &str, path: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect");
        let request =
            format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut response = String::new();
        stream.read_to_string(&mut response).await.expect("read");
        response
    }

    // ---------------- 防休眠状态（阶段 7） ----------------

    #[test]
    fn prevent_sleep_status_json_reports_real_fields() {
        // 关闭状态下的确定性读数。
        jitter_core::host::set_prevent_sleep(false);
        let value = prevent_sleep_status_json();
        for key in ["desired", "active", "state", "onAcPower", "reason"] {
            assert!(value.get(key).is_some(), "缺少字段 {key}");
        }
        let state = value["state"].as_str().unwrap_or_default();
        assert!(
            matches!(state, "desired" | "active" | "degraded" | "unsupported"),
            "非法状态读数 {state}"
        );
        assert_eq!(value["desired"].as_bool(), Some(false));
        assert_eq!(value["active"].as_bool(), Some(false));
        assert_ne!(state, "active", "关闭时不得报告生效");
    }

    #[test]
    fn settings_payload_keeps_desired_compatible_and_adds_status() {
        // 兼容性：preventSleepOnAc（desired）字段保留；新增 preventSleepStatus。
        // desired 与 active 不得混同：库里存了期望开，真实读数仍是关。
        jitter_core::host::set_prevent_sleep(false);
        let payload = attach_prevent_sleep_status(json!({ "preventSleepOnAc": true }));
        assert_eq!(
            payload["preventSleepOnAc"].as_bool(),
            Some(true),
            "desired 字段语义不变"
        );
        let status = &payload["preventSleepStatus"];
        assert!(status.is_object(), "必须返回真实状态对象");
        assert_eq!(status["desired"].as_bool(), Some(false));
        assert_eq!(status["active"].as_bool(), Some(false));
        assert_ne!(status["state"].as_str(), Some("active"));
    }

    #[tokio::test]
    async fn health_reports_prevent_sleep_status() {
        jitter_core::host::set_prevent_sleep(false);
        let response = health_response(true, true);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let value: Json = serde_json::from_slice(&bytes).expect("json");
        let sleep = &value["preventSleep"];
        assert!(sleep.is_object(), "health 必须带防休眠真实读数");
        assert_eq!(sleep["desired"].as_bool(), Some(false));
        assert_eq!(sleep["active"].as_bool(), Some(false));
        assert_ne!(sleep["state"].as_str(), Some("active"));
    }

    #[test]
    fn list_tasks_waiting_for_the_database_does_not_block_the_async_worker() {
        use std::sync::mpsc;
        use std::time::Duration;

        let _serial = TEST_CONFIG_LOCK.blocking_lock();
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-db-heartbeat-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        db::create_task(
            &NewTaskInput {
                name: "database heartbeat".to_string(),
                curl_command: Some("curl http://127.0.0.1:1/".to_string()),
                request: RequestParts {
                    url: "http://127.0.0.1:1/".to_string(),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(3600),
                ..Default::default()
            },
            "heartbeat-task",
            1000,
        )
        .expect("create task");

        let (locked_tx, locked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            db::with_connection(|_| {
                locked_tx.send(()).expect("signal database lock");
                release_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("release database lock");
                Ok(())
            })
            .expect("hold database lock");
        });
        locked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("database lock holder");

        let (heartbeat_tx, heartbeat_rx) = mpsc::channel();
        let (response_tx, response_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .max_blocking_threads(1)
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(async move {
                    let mut request = tokio::spawn(list_tasks());
                    tokio::task::yield_now().await;
                    let mut heartbeat = tokio::time::interval(Duration::from_millis(10));
                    loop {
                        tokio::select! {
                            result = &mut request => {
                                let response = result.expect("list task request");
                                let status = response.status();
                                let bytes = axum::body::to_bytes(
                                    response.into_body(),
                                    1024 * 1024,
                                )
                                .await
                                .expect("response body");
                                let body: Json = serde_json::from_slice(&bytes)
                                    .expect("response json");
                                response_tx.send((status, body)).expect("send response");
                                break;
                            }
                            _ = heartbeat.tick() => {
                                if heartbeat_tx.send(()).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
        });

        let heartbeat_arrived = heartbeat_rx.recv_timeout(Duration::from_secs(2)).is_ok();
        let _ = release_tx.send(());
        holder.join().expect("database lock holder thread");
        worker.join().expect("async worker thread");
        let (status, body) = response_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("list task response");
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(heartbeat_arrived, "数据库等待期间 async worker 心跳停止了");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tasks"].as_array().map(Vec::len), Some(1));
    }

    async fn lifecycle_task(
        name: &str,
    ) -> (std::path::PathBuf, String, jitter_core::config::AppConfig) {
        scheduler::stop().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-lifecycle-{}-{}", name, uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        scheduler::start().await.expect("start scheduler");
        let id = format!("{name}-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: name.to_string(),
                curl_command: Some("curl http://127.0.0.1:1/".to_string()),
                request: RequestParts {
                    url: "http://127.0.0.1:1/".to_string(),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(3600),
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");
        (db_path, id, previous_config)
    }

    async fn cleanup_lifecycle_task(
        db_path: &std::path::Path,
        previous_config: jitter_core::config::AppConfig,
    ) {
        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[tokio::test]
    async fn successful_update_uses_the_graceful_shutdown_path() {
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let response = update_apply_using(
            UpdateApplyBody {
                confirm: Some(true),
            },
            || {
                std::future::ready(updater::UpdateInfo {
                    current: "1.0.0".into(),
                    latest: Some("1.1.0".into()),
                    available: true,
                    notes: None,
                    url: None,
                    published_at: None,
                    asset: None,
                    error: None,
                })
            },
            |_| async { (true, true, "升级完成，正在重启…".into()) },
            move || {
                let _ = shutdown_tx.send(());
            },
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        tokio::time::timeout(std::time::Duration::from_secs(2), shutdown_rx)
            .await
            .expect("升级成功后必须触发关停")
            .expect("关停通知");
    }

    #[tokio::test]
    async fn installed_update_with_failed_restart_does_not_shut_down() {
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let response = update_apply_using(
            UpdateApplyBody {
                confirm: Some(true),
            },
            || {
                std::future::ready(updater::UpdateInfo {
                    current: "1.0.0".into(),
                    latest: Some("1.1.0".into()),
                    available: true,
                    notes: None,
                    url: None,
                    published_at: None,
                    asset: None,
                    error: None,
                })
            },
            |_| async {
                (
                    true,
                    false,
                    "升级已安装，但自动重启失败，请手动重启".into(),
                )
            },
            move || {
                let _ = shutdown_tx.send(());
            },
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let payload: Json = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(payload["ok"], false);
        assert_eq!(payload["installed"], true);
        tokio::time::timeout(std::time::Duration::from_millis(200), shutdown_rx)
            .await
            .expect("检查关停信号超时")
            .expect_err("重启失败时不能发出关停信号");
    }

    #[tokio::test]
    async fn cancelling_update_request_does_not_cancel_a_started_installation() {
        use std::time::Duration;

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let request = tokio::spawn(update_apply_using(
            UpdateApplyBody {
                confirm: Some(true),
            },
            || {
                std::future::ready(updater::UpdateInfo {
                    current: "1.0.0".into(),
                    latest: Some("1.1.0".into()),
                    available: true,
                    notes: None,
                    url: None,
                    published_at: None,
                    asset: None,
                    error: None,
                })
            },
            move |_| async move {
                let _ = started_tx.send(());
                let _ = release_rx.await;
                let _ = finished_tx.send(());
                (false, false, "fixture complete".into())
            },
            || {},
        ));
        tokio::time::timeout(Duration::from_secs(2), started_rx)
            .await
            .expect("installation starts")
            .expect("installation ready");
        request.abort();
        let _ = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .expect("cancelled request exits");
        let _ = release_tx.send(());
        tokio::time::timeout(Duration::from_secs(2), finished_rx)
            .await
            .expect("已开始的升级不得随请求取消而中止")
            .expect("installation finishes");
    }

    #[tokio::test]
    async fn log_time_range_search_bypasses_retention_and_300_limit() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let (db_path, id, previous_config) = lifecycle_task("log-time-range").await;
        let mut base = executor::now_ms() - 100 * 24 * 60 * 60 * 1000;
        base -= base % 60_000;
        for offset in 0..350 {
            db::insert_log(&db::NewLogInput {
                task_id: id.clone(),
                executed_at: base + offset,
                kind: Some(jitter_core::types::LogKind::Task),
                matched: Some(1),
                ..Default::default()
            })
            .expect("log");
        }
        let mut params = std::collections::HashMap::new();
        params.insert("from".to_string(), base.to_string());
        params.insert("to".to_string(), (base + 59_999).to_string());
        params.insert("outcome".to_string(), "success".to_string());
        params.insert("limit".to_string(), "10".to_string());

        let response = list_logs(Path(id.clone()), Query(params.clone())).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        let payload: Json = serde_json::from_slice(&bytes).expect("json response");
        assert_eq!(payload["logs"].as_array().map(Vec::len), Some(10));
        assert_eq!(payload["matched_total"], 350);
        assert_eq!(payload["has_more"], true);

        let last = &payload["logs"][9];
        let before = format!("{}:{}", last["executed_at"].as_i64().unwrap(), last["id"].as_i64().unwrap());
        params.insert("before".to_string(), before);
        let next = list_logs(Path(id), Query(params)).await;
        assert_eq!(next.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(next.into_body(), usize::MAX)
            .await
            .expect("next page body");
        let next_payload: Json = serde_json::from_slice(&bytes).expect("next page json");
        assert_eq!(next_payload["logs"].as_array().map(Vec::len), Some(10));
        assert_eq!(next_payload["matched_total"], 0, "后续页不重复统计总数");
        assert_eq!(next_payload["has_more"], true);

        cleanup_lifecycle_task(&db_path, previous_config).await;
    }

    #[tokio::test]
    async fn stop_start_and_delete_do_not_leak_run_admission() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let (db_path, id, previous_config) = lifecycle_task("stop-start").await;
        assert_eq!(stop_task(Path(id.clone())).await.status(), StatusCode::OK);
        assert_eq!(start_task(Path(id.clone())).await.status(), StatusCode::OK);
        let run = scheduler::begin_task_run(
            &id,
            tokio_util::sync::CancellationToken::new(),
            scheduler::RunAdmission::Manual,
        )
        .await;
        assert!(run.is_admitted(), "停止再启动后必须重新允许手动执行");
        drop(run);

        assert_eq!(delete_task(Path(id.clone())).await.status(), StatusCode::OK);
        assert!(
            matches!(
                scheduler::begin_task_run(
                    &id,
                    tokio_util::sync::CancellationToken::new(),
                    scheduler::RunAdmission::Manual,
                )
                .await,
                scheduler::RunAdmissionResult::Missing
            ),
            "删除后应判定任务不存在，而不是残留阻塞"
        );
        cleanup_lifecycle_task(&db_path, previous_config).await;
    }

    #[tokio::test]
    async fn cancelling_stop_or_delete_releases_run_admission() {
        use std::time::Duration;

        let _serial = TEST_CONFIG_LOCK.lock().await;
        for delete in [false, true] {
            let name = if delete {
                "cancel-delete"
            } else {
                "cancel-stop"
            };
            let (db_path, id, previous_config) = lifecycle_task(name).await;
            let (ready, release) = arm_lifecycle_gate();
            let operation_id = id.clone();
            let operation = tokio::spawn(async move {
                if delete {
                    delete_task(Path(operation_id)).await
                } else {
                    stop_task(Path(operation_id)).await
                }
            });
            tokio::time::timeout(Duration::from_secs(2), ready)
                .await
                .expect("operation reaches cancellation point")
                .expect("operation ready");
            operation.abort();
            let _ = tokio::time::timeout(Duration::from_secs(2), operation)
                .await
                .expect("cancelled operation exits");
            let _ = release.send(());
            let decision = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let decision = scheduler::begin_task_run(
                        &id,
                        tokio_util::sync::CancellationToken::new(),
                        scheduler::RunAdmission::Manual,
                    )
                    .await;
                    if !matches!(decision, scheduler::RunAdmissionResult::Blocked) {
                        break decision;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("detached transition must finish and release admission");
            let correct = if delete {
                matches!(decision, scheduler::RunAdmissionResult::Missing)
            } else {
                decision.is_admitted()
            };
            drop(decision);
            cleanup_lifecycle_task(&db_path, previous_config).await;
            assert!(
                correct,
                "{name} 请求取消后，已开始的转换必须完成且不泄漏准入"
            );
        }
    }

    #[tokio::test]
    async fn cancelling_stop_after_the_write_starts_keeps_admission_closed() {
        use std::sync::mpsc;
        use std::time::Duration;

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let (db_path, id, previous_config) = lifecycle_task("cancel-stop-writing").await;
        let blocker = rusqlite::Connection::open(&db_path).expect("open blocker");
        blocker
            .execute_batch("BEGIN IMMEDIATE")
            .expect("lock writes");

        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let (release_tx, release_rx) = mpsc::channel();
        static BUSY_WITNESS: std::sync::OnceLock<(
            tokio::sync::mpsc::UnboundedSender<()>,
            std::sync::Mutex<Option<mpsc::Receiver<()>>>,
        )> = std::sync::OnceLock::new();
        BUSY_WITNESS
            .set((started_tx, std::sync::Mutex::new(Some(release_rx))))
            .expect("install busy witness");
        fn sqlite_busy(_: i32) -> bool {
            let (started_tx, release) = BUSY_WITNESS.get().expect("busy witness installed");
            let _ = started_tx.send(());
            release
                .lock()
                .expect("busy release")
                .take()
                .expect("busy handler only runs once")
                .recv_timeout(Duration::from_secs(7))
                .is_ok()
        }
        db::with_connection(|conn| {
            let _ = conn.busy_handler(Some(sqlite_busy));
            Ok(())
        })
        .expect("install busy witness");

        let request_id = id.clone();
        let mut request = tokio::spawn(async move { stop_task(Path(request_id)).await });
        tokio::time::timeout(Duration::from_secs(7), async {
            tokio::select! {
                _ = started_rx.recv() => {}
                result = &mut request => {
                    panic!("stop returned before reaching the locked write: {result:?}");
                }
            }
        })
        .await
        .expect("stop write starts and reaches SQLite");
        request.abort();
        let _ = request.await;

        let during_write = tokio::time::timeout(Duration::from_millis(200), async {
            scheduler::begin_task_run(
                &id,
                tokio_util::sync::CancellationToken::new(),
                scheduler::RunAdmission::Manual,
            )
            .await
        })
        .await
        .expect("admission decision must not wait for the cancelled request's write");
        let _ = release_tx.send(());
        blocker
            .execute_batch("ROLLBACK")
            .expect("release SQLite lock");
        db::blocking(|| Ok(()))
            .await
            .expect("wait for started write");
        db::with_connection(|conn| {
            let _ = conn.busy_handler(None);
            Ok(())
        })
        .expect("clear busy witness");

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if scheduler::begin_task_run(
                    &id,
                    tokio_util::sync::CancellationToken::new(),
                    scheduler::RunAdmission::Manual,
                )
                .await
                .is_admitted()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("admission reopens after the started transition finishes");
        cleanup_lifecycle_task(&db_path, previous_config).await;

        assert!(
            matches!(during_write, scheduler::RunAdmissionResult::Blocked),
            "请求断开不能提前解除已开始写入的准入阻塞"
        );
    }

    #[tokio::test]
    async fn delete_database_error_releases_run_admission() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let (db_path, id, previous_config) = lifecycle_task("delete-error").await;
        db::with_connection(|conn| {
            conn.execute_batch("CREATE TRIGGER reject_task_delete BEFORE DELETE ON tasks BEGIN SELECT RAISE(ABORT, 'forced delete failure'); END;")?;
            Ok(())
        })
        .expect("install delete failure trigger");
        assert_eq!(
            delete_task(Path(id.clone())).await.status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert!(
            scheduler::begin_task_run(
                &id,
                tokio_util::sync::CancellationToken::new(),
                scheduler::RunAdmission::Manual,
            )
            .await
            .is_admitted(),
            "删除失败后必须恢复任务准入"
        );
        cleanup_lifecycle_task(&db_path, previous_config).await;
    }

    #[tokio::test]
    async fn cancelling_a_task_transition_releases_run_admission() {
        use std::time::Duration;

        let _serial = TEST_CONFIG_LOCK.lock().await;
        scheduler::stop().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-transition-cancel-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        scheduler::start().await.expect("start scheduler");
        let id = format!("transition-cancel-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: "transition cancellation".to_string(),
                curl_command: Some("curl http://127.0.0.1:1/".to_string()),
                request: RequestParts {
                    url: "http://127.0.0.1:1/".to_string(),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(3600),
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");
        let (ready_rx, release_tx) = arm_lifecycle_gate();
        let update_id = id.clone();
        let update = tokio::spawn(async move {
            update_task(
                axum::extract::Path(update_id),
                axum::Json(json!({
                    "name": "cancelled update",
                    "curl": "curl http://127.0.0.1:1/",
                    "schedule_kind": "interval",
                    "interval_seconds": 3600
                })),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), ready_rx)
            .await
            .expect("transition must reach its cancellation point")
            .expect("transition ready");
        update.abort();
        let _ = tokio::time::timeout(Duration::from_secs(1), update)
            .await
            .expect("cancelled update must exit");
        let _ = release_tx.send(());

        let admitted = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if scheduler::begin_task_run(
                    &id,
                    tokio_util::sync::CancellationToken::new(),
                    scheduler::RunAdmission::Manual,
                )
                .await
                .is_admitted()
                {
                    break true;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("detached update must finish and release admission");
        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(admitted, "请求取消后不得永久泄漏任务准入阻塞计数");
    }

    #[tokio::test]
    async fn cancelling_start_after_the_active_commit_still_finishes_scheduling() {
        use std::time::Duration;

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let (db_path, id, previous_config) = lifecycle_task("cancel-start").await;
        assert_eq!(stop_task(Path(id.clone())).await.status(), StatusCode::OK);
        let stopped = db::blocking({
            let read_id = id.clone();
            move || db::get_task(&read_id)
        })
        .await
        .expect("read stopped task")
        .expect("stopped task");
        assert_eq!(
            stopped.next_run_at, None,
            "测试基线：停止后不应残留执行计划"
        );

        let (ready, release) = arm_lifecycle_gate();
        let start_id = id.clone();
        let request = tokio::spawn(start_task(Path(start_id)));
        tokio::time::timeout(Duration::from_secs(2), ready)
            .await
            .expect("start 必须在 active 状态提交后到达生命周期门")
            .expect("start reaches the gate after the status commit");
        request.abort();
        let _ = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .expect("cancelled start request must exit");
        let _ = release.send(());

        let (scheduled, final_status) = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let task = db::blocking({
                    let read_id = id.clone();
                    move || db::get_task(&read_id)
                })
                .await
                .ok()
                .flatten();
                if let Some(task) = task {
                    if task.next_run_at.is_some() {
                        break (true, Some(task.status));
                    }
                    if task.status != "active" {
                        // 状态被回滚说明收尾没有按旧语义继续。
                        break (false, Some(task.status));
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or((false, None));
        cleanup_lifecycle_task(&db_path, previous_config).await;

        assert_eq!(
            final_status.as_deref(),
            Some("active"),
            "取消后状态写入必须保留"
        );
        assert!(
            scheduled,
            "active 提交后请求被取消，start 也必须完成 schedule_new_task 收尾"
        );
    }

    #[tokio::test]
    async fn cancelled_transition_still_blocks_restore_until_it_finishes() {
        use std::time::Duration;

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let (db_path, id, previous_config) = lifecycle_task("cancel-restore").await;
        let source = backup::create_backup(&db_path, backup::now_ms()).expect("source backup");

        let (ready, release) = arm_lifecycle_gate();
        let delete_id = id.clone();
        let request = tokio::spawn(delete_task(Path(delete_id)));
        tokio::time::timeout(Duration::from_secs(2), ready)
            .await
            .expect("delete must reach the lifecycle gate")
            .expect("delete ready");
        request.abort();
        let _ = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .expect("cancelled delete request must exit");

        let restoring = tokio::spawn(backup_restore(AxumJson(BackupNameBody {
            name: Some(source.name.clone()),
        })));
        let mut restoring = restoring;
        let early = tokio::time::timeout(Duration::from_millis(300), &mut restoring).await;
        let blocked = early.is_err();
        let _ = release.send(());
        let response = match early {
            Ok(result) => result.expect("restore task"),
            Err(_) => tokio::time::timeout(Duration::from_secs(10), &mut restoring)
                .await
                .expect("转换收尾后 restore 必须能继续完成")
                .expect("restore task"),
        };
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("restore body");

        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&db_path.parent().unwrap());

        assert!(
            blocked,
            "请求取消后，restore 必须等待独立转换任务收尾，不能立即关库换库"
        );
        assert_eq!(
            status,
            StatusCode::OK,
            "restore failed: {}",
            String::from_utf8_lossy(&body)
        );
    }

    #[tokio::test]
    async fn drain_task_transitions_waits_for_unfinished_transitions() {
        use std::time::Duration;

        let _serial = TEST_CONFIG_LOCK.lock().await;
        reopen_task_transitions_for_tests();
        let (db_path, id, previous_config) = lifecycle_task("drain-wait").await;
        let (ready, release) = arm_lifecycle_gate();
        let stop_id = id.clone();
        let request = tokio::spawn(stop_task(Path(stop_id)));
        tokio::time::timeout(Duration::from_secs(2), ready)
            .await
            .expect("stop must reach the lifecycle gate")
            .expect("stop ready");
        request.abort();
        let _ = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .expect("cancelled stop request must exit");

        let draining = tokio::spawn(drain_task_transitions());
        let mut draining = draining;
        let early = tokio::time::timeout(Duration::from_millis(300), &mut draining).await;
        let waiting = early.is_err();
        let _ = release.send(());
        match early {
            Ok(result) => result.expect("drain task"),
            Err(_) => {
                tokio::time::timeout(Duration::from_secs(2), &mut draining)
                    .await
                    .expect("转换收尾后 drain 必须返回")
                    .expect("drain task");
            }
        }
        cleanup_lifecycle_task(&db_path, previous_config).await;

        assert!(
            waiting,
            "drain_task_transitions 必须等待未完成的独立转换任务，不能让关停绕过收尾"
        );
        reopen_task_transitions_for_tests();
    }

    #[tokio::test]
    async fn drain_task_transitions_rejects_new_transitions_after_closing_the_registry() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let _serial = TEST_CONFIG_LOCK.lock().await;
        reopen_task_transitions_for_tests();
        drain_task_transitions().await;
        let ran = Arc::new(AtomicBool::new(false));
        let operation_ran = ran.clone();
        let response = task_transition("drain-closed".to_string(), move || async move {
            operation_ran.store(true, Ordering::SeqCst);
            StatusCode::OK.into_response()
        })
        .await;

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!ran.load(Ordering::SeqCst), "关停后不得再启动转换任务");
        reopen_task_transitions_for_tests();
    }

    #[tokio::test]
    async fn a_run_arriving_during_config_save_cannot_use_the_new_config_with_the_old_plan() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-config-race-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        scheduler::start().await.expect("start scheduler");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture listener");
        let address = listener.local_addr().expect("fixture address");
        let id = format!("config-race-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: "config race".to_string(),
                curl_command: Some(format!("curl http://{address}/")),
                request: RequestParts {
                    url: format!("http://{address}/"),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(60),
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");
        let requests = Arc::new(AtomicUsize::new(0));
        let fixture_requests = requests.clone();
        let fixture = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                fixture_requests.fetch_add(1, Ordering::SeqCst);
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });

        let (ready, release) = arm_lifecycle_gate();
        let update_id = id.clone();
        let updating = tokio::spawn(update_task(
            Path(update_id),
            AxumJson(json!({
                "name": "config race",
                "schedule_kind": "interval",
                "interval_seconds": 300,
                "curl": format!("curl http://{address}/")
            })),
        ));
        tokio::time::timeout(std::time::Duration::from_secs(5), ready)
            .await
            .expect("config save must reach the lifecycle gate")
            .expect("config save ready");
        let committed = db::get_task(&id)
            .expect("read committed task")
            .expect("task");
        assert_eq!(committed.interval_seconds, Some(300));
        let run = run_task(Path(id.clone())).await;
        let _ = release.send(());
        let update = updating.await.expect("update task");

        fixture.abort();
        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            run.status(),
            StatusCode::CONFLICT,
            "新配置提交后、新计划安装前不得接纳执行"
        );
        assert_eq!(update.status(), StatusCode::OK);
        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "竞态请求不能到达目标服务"
        );
    }

    #[tokio::test]
    async fn a_run_arriving_during_stop_cannot_slip_past_the_status_change() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-stop-race-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        scheduler::start().await.expect("start scheduler");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture listener");
        let address = listener.local_addr().expect("fixture address");
        let id = format!("stop-race-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: "stop race".to_string(),
                curl_command: Some(format!("curl http://{address}/")),
                request: RequestParts {
                    url: format!("http://{address}/"),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(60),
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");
        let requests = Arc::new(AtomicUsize::new(0));
        let fixture_requests = requests.clone();
        let fixture = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                fixture_requests.fetch_add(1, Ordering::SeqCst);
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });

        let (ready, release) = arm_lifecycle_gate();
        let stop_id = id.clone();
        let stopping = tokio::spawn(stop_task(Path(stop_id)));
        tokio::time::timeout(std::time::Duration::from_secs(5), ready)
            .await
            .expect("stop must reach the lifecycle gate")
            .expect("stop ready");
        let run = run_task(Path(id.clone())).await;
        let _ = release.send(());
        let stop = stopping.await.expect("stop task");

        fixture.abort();
        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            run.status(),
            StatusCode::CONFLICT,
            "停止写入期间不得接纳新执行"
        );
        assert_eq!(stop.status(), StatusCode::OK);
        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "竞态请求不能到达目标服务"
        );
    }

    #[tokio::test]
    async fn a_run_arriving_during_delete_cannot_slip_past_the_row_removal() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-delete-race-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        scheduler::start().await.expect("start scheduler");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture listener");
        let address = listener.local_addr().expect("fixture address");
        let id = format!("delete-race-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: "delete race".to_string(),
                curl_command: Some(format!("curl http://{address}/")),
                request: RequestParts {
                    url: format!("http://{address}/"),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(60),
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");
        let requests = Arc::new(AtomicUsize::new(0));
        let fixture_requests = requests.clone();
        let fixture = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                fixture_requests.fetch_add(1, Ordering::SeqCst);
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });

        let (ready, release) = arm_lifecycle_gate();
        let delete_id = id.clone();
        let deleting = tokio::spawn(delete_task(Path(delete_id)));
        tokio::time::timeout(std::time::Duration::from_secs(5), ready)
            .await
            .expect("delete must reach the lifecycle gate")
            .expect("delete ready");
        let run = run_task(Path(id.clone())).await;
        let _ = release.send(());
        let delete = deleting.await.expect("delete task");

        fixture.abort();
        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            run.status(),
            StatusCode::CONFLICT,
            "删除写入期间不得接纳新执行"
        );
        assert_eq!(delete.status(), StatusCode::OK);
        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "竞态请求不能到达目标服务"
        );
    }

    #[tokio::test]
    async fn runtime_activation_routes_are_mounted_behind_the_local_boundary() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let previous_port = ACTUAL_PORT.load(Ordering::Relaxed);
        let mut config = previous_config.clone();
        config.host = "127.0.0.1".to_string();
        jitter_core::config::set_active_config(config);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("runtime listener");
        let address = listener.local_addr().expect("runtime address");
        ACTUAL_PORT.store(address.port(), Ordering::Relaxed);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, build_router()).await;
        });
        let client = reqwest::Client::new();

        for path in [
            "/api/runtime/identity",
            "/api/runtime/events",
            "/api/runtime/activate",
            "/api/runtime/activate/ack",
        ] {
            let response = client
                .get(format!("http://{address}{path}"))
                .send()
                .await
                .expect("runtime response");
            assert_ne!(response.status(), StatusCode::NOT_FOUND, "{path} 必须挂载");
        }

        server.abort();
        jitter_core::config::set_active_config(previous_config);
        ACTUAL_PORT.store(previous_port, Ordering::Relaxed);
    }

    #[tokio::test]
    async fn writes_wait_while_restore_holds_the_exclusive_gate() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let previous_port = ACTUAL_PORT.load(Ordering::Relaxed);
        let mut config = previous_config.clone();
        config.host = "127.0.0.1".to_string();
        jitter_core::config::set_active_config(config);
        let (address, server) = test_server().await;
        ACTUAL_PORT.store(address.port(), Ordering::Relaxed);
        let restore_permit = RESTORE_GATE.write().await;
        let mut response = tokio::spawn(test_request(address, "POST", "/api/settings"));

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut response)
                .await
                .is_err(),
            "恢复换库期间，写请求不能进入处理器"
        );
        drop(restore_permit);
        assert!(response
            .await
            .expect("request task")
            .starts_with("HTTP/1.1 200"));
        server.abort();

        jitter_core::config::set_active_config(previous_config);
        ACTUAL_PORT.store(previous_port, Ordering::Relaxed);
    }

    #[tokio::test]
    async fn restore_bypasses_the_shared_gate_to_avoid_self_deadlock() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let previous_port = ACTUAL_PORT.load(Ordering::Relaxed);
        let mut config = previous_config.clone();
        config.host = "127.0.0.1".to_string();
        jitter_core::config::set_active_config(config);
        let (address, server) = test_server().await;
        ACTUAL_PORT.store(address.port(), Ordering::Relaxed);
        let _write_permit = RESTORE_GATE.write().await;

        let response = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            test_request(address, "POST", "/api/backup/restore"),
        )
        .await
        .expect("恢复请求不能先获取共享锁再等待自己的独占锁");
        assert!(response.starts_with("HTTP/1.1 200"));
        server.abort();

        jitter_core::config::set_active_config(previous_config);
        ACTUAL_PORT.store(previous_port, Ordering::Relaxed);
    }

    /// 恢复备份会把整个库换掉，密码模式缓存必须跟着刷新。
    ///
    /// 不刷新会有两个方向的真实事故：
    /// - 旧模式 enabled、新库没有密码 → 所有人（含管理员）被挡在登录页且无法登录；
    /// - 旧模式 disabled、新库有密码 → 鉴权直接失效，直到有人重启进程才发现。
    #[tokio::test]
    async fn restoring_a_backup_refreshes_the_access_password_mode_cache() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-auth-restore-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let db_text = db_path.to_string_lossy().to_string();
        let mut config = previous_config.clone();
        config.host = "127.0.0.1".to_string();
        config.db_path = db_text.clone();
        config.bind_session_to_ip = false;
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_text)).expect("init db");
        jitter_core::auth::invalidate_mode_cache();

        // 1) 先做一份「没有访问密码」的备份（相当于旧版本留下的备份）。
        let backup = jitter_core::backup::create_backup(
            &db_path,
            jitter_core::executor::now_ms(),
        )
        .expect("create backup");

        // 2) 当前库开启访问密码，让缓存进入 enabled。
        jitter_core::auth::set_password("abcd1234").expect("set password");
        jitter_core::auth::invalidate_mode_cache();
        assert_eq!(
            jitter_core::auth::cached_mode(),
            jitter_core::auth::AuthMode::Enabled
        );

        // 3) 恢复那份没有密码的备份。
        db::close_db();
        let backup_path =
            jitter_core::backup::validate_restore_backup(&db_path, &backup.name).expect("validate");
        jitter_core::backup::swap_database_with_version(&db_path, &backup_path, db::SCHEMA_VERSION)
            .expect("swap db");
        restart_service_after_restore(&db_text).await.expect("restart");

        // 4) 缓存必须回到 disabled，且库确实没有密码了（否则要么锁死要么放行）。
        assert_eq!(
            jitter_core::auth::cached_mode(),
            jitter_core::auth::AuthMode::Disabled,
            "恢复后必须按新库的模式判断"
        );
        assert_eq!(db::auth_credential_hash().expect("hash"), None);

        scheduler::stop().await;
        db::close_db();
        jitter_core::auth::invalidate_mode_cache();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_browser_hides_the_auth_tables() {
        // 密码哈希与会话哈希不该被界面读出来（用户要的是「库里扫不出来」）。
        assert!(is_hidden_table("auth_credential"));
        assert!(is_hidden_table(" auth_sessions "));
        assert!(is_hidden_table("AUTH_CREDENTIAL"));
        assert!(!is_hidden_table("tasks"));
        assert!(!is_hidden_table("settings"));
    }

    #[tokio::test]
    async fn manual_run_distinguishes_missing_tasks_from_busy_tasks() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-run-status-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        scheduler::start().await.expect("start scheduler");

        let missing = run_task(Path(format!("missing-{}", uuid()))).await;
        let id = format!("busy-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: "busy".to_string(),
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(60),
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");
        let scheduler::RunAdmissionResult::Admitted(_run, _task) = scheduler::begin_task_run(
            &id,
            tokio_util::sync::CancellationToken::new(),
            scheduler::RunAdmission::Manual,
        )
        .await
        else {
            panic!("reserve manual run");
        };
        let busy = run_task(Path(id.clone())).await;
        drop(_run);
        db::close_db();
        let unreadable = run_task(Path(id)).await;

        scheduler::stop().await;
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(busy.status(), StatusCode::CONFLICT);
        assert_eq!(unreadable.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn cancelling_pause_does_not_cancel_an_in_flight_manual_run() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-resume-run-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        scheduler::start().await.expect("start scheduler");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture listener");
        let fixture_address = listener.local_addr().expect("fixture address");
        let id = format!("resume-run-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: "resume during run".to_string(),
                curl_command: Some(format!("curl http://{fixture_address}/slow")),
                request: RequestParts {
                    url: format!("http://{fixture_address}/slow"),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(60),
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");
        let now = executor::now_ms();
        db::set_task_pause(&id, Some((now, now + 60_000)), Some(now + 60_000), now)
            .expect("pause task");

        let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let fixture = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer).await.expect("read request");
            let _ = arrived_tx.send(());
            let _ = release_rx.await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .expect("write response");
        });

        let mut running = tokio::spawn(run_task(Path(id.clone())));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                response = &mut running => panic!(
                    "manual run exited before reaching fixture: {:?}",
                    response.expect("manual run task").status()
                ),
                arrived = arrived_rx => arrived.expect("fixture arrival"),
            }
        })
        .await
        .expect("request must reach fixture");
        let resume = resume_task(Path(id.clone())).await;
        let running_count_after_resume = scheduler::running_count();
        let _ = release_tx.send(());
        let run_response = running.await.expect("manual run task");
        let run_body = axum::body::to_bytes(run_response.into_body(), 1024 * 1024)
            .await
            .expect("run body");
        let run_result: Json = serde_json::from_slice(&run_body).expect("run json");
        fixture.abort();
        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(resume.status(), StatusCode::OK);
        assert_eq!(
            running_count_after_resume, 1,
            "取消暂停只能撤销未来计划，不能撤掉在途运行"
        );
        assert_eq!(run_result["aborted"], false, "在途请求不能被取消暂停中断");
    }

    #[tokio::test]
    async fn pause_starting_tomorrow_keeps_todays_plan_and_resume_replans_after_pause() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-pause-plan-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        scheduler::start().await.expect("start scheduler");

        let id = format!("pause-plan-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: "pause plan".to_string(),
                request: RequestParts {
                    url: "http://127.0.0.1:1/".to_string(),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(3600),
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");

        let now = executor::now_ms();
        let tomorrow = jitter_core::window::start_of_local_day(now, 1);
        // 选一个今天内（严格早于明天零点）的计划时刻。
        let planned = if now + 60_000 < tomorrow {
            now + 60_000
        } else {
            (tomorrow - 1).max(now)
        };
        db::update_task_next_run(&id, Some(planned), now).expect("set today's plan");

        let response = pause_task(
            Path(id.clone()),
            AxumJson(json!({ "days": 1, "starts_today": false })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let payload: Json = serde_json::from_slice(&body).expect("json");
        assert_eq!(
            payload["task"]["next_run_at"].as_i64(),
            Some(planned),
            "明天开始暂停不能取消今天的计划"
        );
        let paused = db::get_task(&id).expect("read").expect("task");
        assert_eq!(
            paused.paused_until,
            Some(jitter_core::window::start_of_local_day(now, 2)),
            "从明天开始暂停 1 天覆盖明天一整天"
        );
        assert_eq!(paused.next_run_at, Some(planned));

        // 改成今天开始暂停：从暂停结束后的第一个可执行时刻重新规划。
        let response = pause_task(
            Path(id.clone()),
            AxumJson(json!({ "days": 1, "starts_today": true })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let paused = db::get_task(&id).expect("read").expect("task");
        assert!(
            paused.next_run_at.is_some_and(|target| target >= tomorrow),
            "暂停期间不能安排执行，实际 {:?}",
            paused.next_run_at
        );

        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restore_cancels_an_in_flight_manual_run_without_waiting_for_its_http_guard() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let previous_port = ACTUAL_PORT.load(Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jitter-restore-manual-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        config.host = "127.0.0.1".to_string();
        jitter_core::config::set_active_config(config);
        ACTUAL_PORT.store(3111, Ordering::Relaxed);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        scheduler::start().await.expect("start scheduler");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture listener");
        let fixture_address = listener.local_addr().expect("fixture address");
        let id = format!("restore-manual-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: "restore manual".to_string(),
                curl_command: Some(format!("curl http://{fixture_address}/slow")),
                request: RequestParts {
                    url: format!("http://{fixture_address}/slow"),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");
        let source = backup::create_backup(&db_path, backup::now_ms()).expect("source backup");
        let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
        let fixture = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer).await.expect("read request");
            let _ = arrived_tx.send(());
            std::future::pending::<()>().await;
        });
        let router = Router::new()
            .route("/api/tasks/:id/run", post(run_task))
            .route("/api/backup/restore", post(backup_restore))
            .layer(middleware::from_fn(local_boundary_middleware));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("api listener");
        let api_address = listener.local_addr().expect("api address");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        async fn request(
            address: std::net::SocketAddr,
            path: String,
            body: String,
        ) -> (StatusCode, String) {
            let mut stream = tokio::net::TcpStream::connect(address)
                .await
                .expect("connect api");
            let request = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:3111\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(request.as_bytes())
                .await
                .expect("write api");
            let mut response = String::new();
            stream
                .read_to_string(&mut response)
                .await
                .expect("read api");
            let (head, body) = response.split_once("\r\n\r\n").expect("response body");
            let status = head
                .lines()
                .next()
                .expect("status line")
                .split_whitespace()
                .nth(1)
                .expect("status code")
                .parse::<u16>()
                .expect("numeric status");
            (
                StatusCode::from_u16(status).expect("valid status"),
                body.to_string(),
            )
        }

        let mut running = tokio::spawn(request(
            api_address,
            format!("/api/tasks/{id}/run"),
            String::new(),
        ));
        tokio::time::timeout(std::time::Duration::from_secs(5), arrived_rx)
            .await
            .expect("manual request must reach fixture")
            .expect("fixture arrival");
        let restore_body =
            serde_json::to_string(&json!({ "name": source.name })).expect("restore json");
        let mut restoring = tokio::spawn(request(
            api_address,
            "/api/backup/restore".to_string(),
            restore_body,
        ));
        let restore_result =
            tokio::time::timeout(std::time::Duration::from_secs(2), &mut restoring).await;
        let restore_status = restore_result
            .as_ref()
            .ok()
            .and_then(|result| result.as_ref().ok())
            .map(|(status, _)| *status);
        let restore_response_body = if let Ok(Ok((_, body))) = restore_result {
            body
        } else {
            String::new()
        };
        let run_response =
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut running).await;
        let (run_status, run_result) = if let Ok(Ok((status, body))) = run_response {
            (
                Some(status),
                Some(serde_json::from_slice::<Json>(body.as_bytes()).expect("run json")),
            )
        } else {
            (None, None)
        };
        let running_count = scheduler::running_count();
        restoring.abort();
        running.abort();
        server.abort();
        fixture.abort();
        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        ACTUAL_PORT.store(previous_port, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            restore_status,
            Some(StatusCode::OK),
            "restore 必须能取消在途手动执行，不能被 HTTP 读锁反堵：{}",
            restore_response_body
        );
        assert_eq!(running_count, 0, "restore 返回前必须等手动执行收尾");
        assert_eq!(run_status, Some(StatusCode::OK));
        assert_eq!(
            run_result.expect("manual run response")["aborted"],
            true,
            "restore 应通过取消 token 中断在途请求"
        );
    }

    #[tokio::test]
    async fn cancelling_restore_after_the_database_closes_still_finishes_the_swap() {
        use std::time::Duration;

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!("jitter-restore-cancel-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");
        db::create_task(
            &NewTaskInput {
                name: "restored".to_string(),
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(3600),
                ..Default::default()
            },
            "restored",
            1000,
        )
        .expect("create restored task");
        let source = backup::create_backup(&db_path, backup::now_ms()).expect("source backup");
        db::create_task(
            &NewTaskInput {
                name: "after backup".to_string(),
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(3600),
                ..Default::default()
            },
            "after-backup",
            1000,
        )
        .expect("create later task");

        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *LIFECYCLE_READY.lock().expect("lifecycle ready") = Some(closed_tx);
        *LIFECYCLE_RELEASE.lock().expect("lifecycle release") = Some(release_rx);

        let mut restoring = tokio::spawn(backup_restore(AxumJson(BackupNameBody {
            name: Some(source.name),
        })));
        tokio::time::timeout(Duration::from_secs(2), closed_rx)
            .await
            .expect("restore must close the database")
            .expect("closed signal");
        restoring.abort();
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut restoring)
            .await
            .expect("cancelled restore request must exit");
        let _ = release_tx.send(());
        let _ = db::blocking(|| Ok(())).await;

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let restored = loop {
            match db::blocking(|| db::get_task("restored")).await {
                Ok(Some(_)) => break true,
                Ok(None) => break false,
                Err(_) if std::time::Instant::now() < deadline => {
                    tokio::task::yield_now().await;
                }
                Err(_) => break false,
            }
        };
        if !restored {
            db::init_db(Some(&db_path.to_string_lossy())).expect("reopen after failed restore");
        }
        let later_task = db::blocking(|| db::get_task("after-backup"))
            .await
            .expect("read later task");
        scheduler::stop().await;
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(restored, "请求取消后，已关库的恢复必须继续完成换库");
        assert!(later_task.is_none(), "恢复完成后不得保留备份后的任务");
    }

    #[tokio::test]
    async fn restore_safety_snapshot_waits_for_the_scheduled_run_to_finish() {
        use tokio::io::AsyncReadExt;

        let _serial = TEST_CONFIG_LOCK.lock().await;
        let previous_config = get_active_config();
        let dir = std::env::temp_dir().join(format!(
            "jitter-restore-order-{}-{}",
            std::process::id(),
            uuid()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = previous_config.clone();
        config.db_path = db_path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture listener");
        let fixture_address = listener.local_addr().expect("fixture address");
        let id = format!("restore-order-{}", uuid());
        db::create_task(
            &NewTaskInput {
                name: "restore order".to_string(),
                curl_command: Some(format!("curl http://{fixture_address}/slow")),
                request: RequestParts {
                    url: format!("http://{fixture_address}/slow"),
                    method: "GET".to_string(),
                    headers: Some("{}".to_string()),
                    body: None,
                    options: Some("{}".to_string()),
                },
                window_start: "10:10".to_string(),
                window_end: "10:20".to_string(),
                schedule_kind: Some("interval".to_string()),
                interval_seconds: Some(1),
                ..Default::default()
            },
            &id,
            1000,
        )
        .expect("create task");
        let source = backup::create_backup(&db_path, backup::now_ms()).expect("source backup");
        scheduler::start().await.expect("start scheduler");
        let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
        let fixture = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer).await.expect("read request");
            let _ = arrived_tx.send(());
            std::future::pending::<()>().await;
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), arrived_rx)
            .await
            .expect("request must reach fixture")
            .expect("fixture arrival");

        let response = backup_restore(AxumJson(BackupNameBody {
            name: Some(source.name),
        }))
        .await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("restore body");
        assert_eq!(
            scheduler::running_count(),
            0,
            "恢复前必须等真实调度执行收尾"
        );
        fixture.abort();

        let safety_name = if status == StatusCode::OK {
            let value: Json = serde_json::from_slice(&body).expect("restore json");
            value["safety_backup"]
                .as_str()
                .expect("safety name")
                .to_string()
        } else {
            String::new()
        };
        let safety_log_count = if safety_name.is_empty() {
            0
        } else {
            let safety_path = backup::get_backup_dir(&db_path).join(safety_name);
            let connection = rusqlite::Connection::open(safety_path).expect("open safety snapshot");
            connection
                .query_row(
                    "SELECT COUNT(*) FROM logs WHERE task_id = ?1 AND run_source = 'scheduled'",
                    [&id],
                    |row| row.get::<_, i64>(0),
                )
                .expect("count safety logs")
        };

        scheduler::stop().await;
        scheduler::start()
            .await
            .expect("restore scheduler test state");
        db::close_db();
        jitter_core::config::set_active_config(previous_config);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            status,
            StatusCode::OK,
            "restore failed: {}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            safety_log_count, 1,
            "安全快照必须包含停止调度前已收尾的在途执行"
        );
    }

    #[tokio::test]
    async fn browser_boundary_middleware_enforces_host_and_origin_on_the_wire() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        let _serial = TEST_CONFIG_LOCK.lock().await;

        let previous_config = jitter_core::config::get_active_config();
        let previous_port = ACTUAL_PORT.load(Ordering::Relaxed);
        let mut config = previous_config.clone();
        config.host = "127.0.0.1".to_string();
        jitter_core::config::set_active_config(config);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        ACTUAL_PORT.store(address.port(), Ordering::Relaxed);
        let router = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(middleware::from_fn(local_boundary_middleware));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        async fn request(address: std::net::SocketAddr, headers: &str) -> String {
            let mut stream = TcpStream::connect(address).await.expect("connect");
            let request = format!("GET / HTTP/1.1\r\n{headers}\r\nConnection: close\r\n\r\n");
            stream.write_all(request.as_bytes()).await.expect("write");
            let mut response = String::new();
            stream.read_to_string(&mut response).await.expect("read");
            response
        }

        let host = format!("Host: 127.0.0.1:{}\r\n", address.port());
        let foreign = request(
            address,
            &format!("Host: evil.example:{}\r\n", address.port()),
        )
        .await;
        assert!(foreign.starts_with("HTTP/1.1 403"));
        let cross_origin =
            request(address, &format!("{host}Origin: http://evil.example\r\n")).await;
        assert!(cross_origin.starts_with("HTTP/1.1 403"));
        let local = request(address, &host).await;
        assert!(local.starts_with("HTTP/1.1 200"));
        let same_origin = request(
            address,
            &format!("{host}Origin: http://127.0.0.1:{}\r\n", address.port()),
        )
        .await;
        assert!(same_origin.starts_with("HTTP/1.1 200"));

        server.abort();
        ACTUAL_PORT.store(previous_port, Ordering::Relaxed);
        jitter_core::config::set_active_config(previous_config);
    }

    #[test]
    fn restore_failure_does_not_hide_service_recovery_errors() {
        let (status, message) = restore_failure(
            "换库后初始化失败",
            Ok(true),
            Err("数据库仍无法打开".to_string()),
        );
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(message.contains("服务恢复失败"), "{message}");
        assert!(message.contains("数据库仍无法打开"), "{message}");
    }

    #[test]
    fn restore_failure_reports_the_actual_rollback_result() {
        let (status, message) = restore_failure("初始化失败", Ok(true), Ok(()));
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(message.contains("已回滚"), "{message}");

        let (status, message) = restore_failure("初始化失败", Ok(false), Ok(()));
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(message.contains("没有可回滚副本"), "{message}");

        let (status, message) = restore_failure(
            "初始化失败",
            Err("安全副本 rename 失败".to_string()),
            Ok(()),
        );
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(message.contains("回滚也失败"), "{message}");
    }

    #[tokio::test]
    async fn run_response_does_not_call_a_failed_notification_successful() {
        let response = run_response(executor::RunOutcome {
            main_log_id: 8,
            status: Some(200),
            aborted: false,
            matched: true,
            skipped: false,
            error: None,
            notify_log_id: Some(9),
            notify_sent: false,
            notify_status: Some(500),
            notify_error: Some("通知返回 HTTP 500".to_string()),
            duration_ms: 12,
        });
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        let body: Json = serde_json::from_slice(&bytes).expect("json response");
        assert_eq!(body["notifySent"], false);
        assert_eq!(body["notifyStatus"], 500);
        assert_eq!(body["notifyError"], "通知返回 HTTP 500");
    }

    #[tokio::test]
    async fn curl_parse_errors_identify_the_form_field() {
        let invalid_curl = "curl -X GET https://example.com/?group= lhcz";
        let cases = [
            (
                "curl",
                json!({
                    "name": "request error",
                    "curl": invalid_curl,
                    "schedule_kind": "interval",
                    "interval_seconds": 60
                }),
            ),
            (
                "notifyCurl",
                json!({
                    "name": "notify error",
                    "curl": "curl 'https://example.com/api'",
                    "schedule_kind": "interval",
                    "interval_seconds": 60,
                    "notify_enabled": true,
                    "notify_curl": invalid_curl
                }),
            ),
            (
                "condCurl",
                json!({
                    "name": "precheck error",
                    "curl": "curl 'https://example.com/api'",
                    "schedule_kind": "interval",
                    "interval_seconds": 60,
                    "precheck_enabled": true,
                    "precheck_curl": invalid_curl
                }),
            ),
        ];

        for (field, body) in cases {
            let response = create_task(AxumJson(body)).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("response body");
            let payload: Json = serde_json::from_slice(&bytes).expect("json response");
            assert_eq!(payload["field"], field, "{payload}");
            assert_eq!(payload["code"], "TASK_CURL_INVALID", "{payload}");
            assert!(payload["error"].as_str().unwrap_or_default().contains("单引号"));
        }
    }

    #[test]
    fn copied_task_status_is_parsed() {
        let input = parse_task_input(&json!({
            "name": "copy",
            "url": "https://example.com",
            "schedule_kind": "interval",
            "interval_seconds": 60,
            "status": "stopped"
        }))
        .expect("valid task");
        assert_eq!(input.status.as_deref(), Some("stopped"));
    }

    #[test]
    fn invalid_task_status_is_rejected() {
        assert!(parse_task_input(&json!({
            "name": "copy",
            "url": "https://example.com",
            "schedule_kind": "interval",
            "interval_seconds": 60,
            "status": "paused"
        }))
        .is_err());
    }

    #[test]
    fn browser_boundary_rejects_foreign_hosts_and_origins() {
        let none: &[String] = &[];
        assert!(host_is_allowed("127.0.0.1:3000", "127.0.0.1", 3000, none, false));
        assert!(host_is_allowed("localhost:3000", "127.0.0.1", 3000, none, false));
        assert!(!host_is_allowed("evil.example:3000", "127.0.0.1", 3000, none, false));
        assert!(!host_is_allowed("127.0.0.1:4000", "127.0.0.1", 3000, none, false));

        // 绑定通配地址（服务器部署）时：内网 IP 和内网域名都要能访问，
        // 但端口仍然必须精确匹配，且非法主机名不能放行。
        let none: &[String] = &[];
        assert!(host_is_allowed("10.1.2.3:8080", "0.0.0.0", 8080, none, false));
        assert!(host_is_allowed("jitter.corp.local:8080", "0.0.0.0", 8080, none, false));
        assert!(host_is_allowed("jitter:8080", "0.0.0.0", 8080, none, false));
        assert!(!host_is_allowed("jitter.corp.local:9090", "0.0.0.0", 8080, none, false));
        assert!(!host_is_allowed("0.0.0.0:8080", "0.0.0.0", 8080, none, false));
        assert!(!host_is_allowed("bad_name*:8080", "0.0.0.0", 8080, none, false));

        // 配了白名单就只认白名单（回环始终可用，便于本机排查）。
        let allow = vec!["jitter.corp.local".to_string()];
        assert!(host_is_allowed("jitter.corp.local:8080", "0.0.0.0", 8080, &allow, false));
        assert!(host_is_allowed("127.0.0.1:8080", "0.0.0.0", 8080, &allow, false));
        assert!(!host_is_allowed("other.corp.local:8080", "0.0.0.0", 8080, &allow, false));

        // 反向代理：trustProxy 时允许标准端口/无端口（443/80），
        // 白名单主机还允许反代使用自定义外部端口；不信任代理时不放行。
        assert!(!host_is_allowed(
            "jitter.corp.local",
            "0.0.0.0",
            8080,
            &allow,
            false
        ));
        assert!(host_is_allowed(
            "jitter.corp.local",
            "0.0.0.0",
            8080,
            &allow,
            true
        ));
        assert!(host_is_allowed(
            "jitter.corp.local:443",
            "0.0.0.0",
            8080,
            &allow,
            true
        ));
        assert!(host_is_allowed(
            "jitter.corp.local:8443",
            "0.0.0.0",
            8080,
            &allow,
            true
        ));
        assert!(!host_is_allowed(
            "other.corp.local",
            "0.0.0.0",
            8080,
            &allow,
            true
        ));

        assert!(origin_is_allowed("http://127.0.0.1:3000", "127.0.0.1:3000"));
        assert!(origin_is_allowed("http://localhost:3000", "localhost:3000"));
        assert!(!origin_is_allowed("https://evil.example", "127.0.0.1:3000"));
        assert!(origin_is_allowed("http://127.0.0.1", "127.0.0.1:80"));
        assert!(!origin_is_allowed("null", "127.0.0.1:3000"));
        // HTTPS 443：浏览器 Origin 与 Host 都不带端口。
        assert!(origin_is_allowed(
            "https://jitter.corp.example.com",
            "jitter.corp.example.com"
        ));
        assert!(origin_is_allowed(
            "https://jitter.corp.example.com:443",
            "jitter.corp.example.com"
        ));
        assert!(origin_is_allowed(
            "http://jitter.corp.example.com",
            "jitter.corp.example.com"
        ));
        assert!(!origin_is_allowed(
            "https://jitter.corp.example.com:8443",
            "jitter.corp.example.com"
        ));
        assert!(!origin_is_allowed(
            "https://jitter.corp.example.com",
            "jitter.corp.example.com:8443"
        ));
    }

    #[test]
    fn health_is_not_ok_when_the_database_is_unreadable() {
        assert_eq!(health_response(true, true).status(), StatusCode::OK);
        assert_eq!(
            health_response(false, true).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    /// 4xx 是请求本身的问题，不该把后台标记成「降级」；
    /// 只有 5xx 才算后台故障。合在一个用例里，避免共享的 LAST_ERROR 互相干扰。
    #[test]
    fn only_server_errors_mark_the_service_as_degraded() {
        {
            let mut guard = last_error_slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = None;
        }

        let _ = error_response(StatusCode::BAD_REQUEST, "表不存在：nope");
        assert!(
            last_error_slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_none(),
            "4xx 不应把后台标记成降级"
        );

        let _ = error_response(StatusCode::INTERNAL_SERVER_ERROR, "boom");
        assert!(
            last_error_slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_some(),
            "5xx 必须让界面知道后台出问题了"
        );
    }

    // ---------------- 接口调试工作区 API（2026-12-21） ----------------

    struct WorkspaceFixture {
        address: std::net::SocketAddr,
        server: tokio::task::JoinHandle<()>,
        dir: std::path::PathBuf,
        previous_config: jitter_core::config::AppConfig,
        previous_port: u16,
        client: reqwest::Client,
    }

    impl WorkspaceFixture {
        fn url(&self, path: &str) -> String {
            format!("http://{}{}", self.address, path)
        }

        async fn send(&self, request: reqwest::RequestBuilder) -> (StatusCode, Json) {
            let response = request.send().await.expect("HTTP request");
            let status =
                StatusCode::from_u16(response.status().as_u16()).expect("valid status code");
            let text = response.text().await.expect("response text");
            let value = serde_json::from_str::<Json>(&text)
                .unwrap_or_else(|_| json!({ "raw": text }));
            (status, value)
        }

        async fn get(&self, path: &str) -> (StatusCode, Json) {
            self.send(self.client.get(self.url(path))).await
        }

        async fn post(&self, path: &str, body: Json) -> (StatusCode, Json) {
            self.send(self.client.post(self.url(path)).json(&body)).await
        }

        async fn put(&self, path: &str, body: Json) -> (StatusCode, Json) {
            self.send(self.client.put(self.url(path)).json(&body)).await
        }

        async fn patch(&self, path: &str, body: Json) -> (StatusCode, Json) {
            self.send(self.client.patch(self.url(path)).json(&body)).await
        }

        async fn delete(&self, path: &str) -> (StatusCode, Json) {
            self.send(self.client.delete(self.url(path))).await
        }

        async fn finish(self) {
            scheduler::stop().await;
            self.server.abort();
            jitter_core::db::close_db();
            jitter_core::auth::invalidate_mode_cache();
            jitter_core::config::set_active_config(self.previous_config);
            ACTUAL_PORT.store(self.previous_port, Ordering::Relaxed);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// 每个 API 测试独立的临时库 + 本机路由；必须已持有 TEST_CONFIG_LOCK。
    async fn workspace_fixture(
        configure: impl FnOnce(&mut jitter_core::config::AppConfig),
    ) -> WorkspaceFixture {
        scheduler::stop().await;
        let previous_config = get_active_config();
        let previous_port = ACTUAL_PORT.load(Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jitter-workspace-api-{}", uuid()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("app.db");
        let mut config = jitter_core::config::AppConfig::default();
        config.host = "127.0.0.1".to_string();
        config.db_path = db_path.to_string_lossy().to_string();
        config.auto_increment_port = false;
        config.bind_session_to_ip = false;
        configure(&mut config);
        jitter_core::config::set_active_config(config);
        db::init_db(Some(&db_path.to_string_lossy())).expect("init db");
        jitter_core::auth::invalidate_mode_cache();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        ACTUAL_PORT.store(address.port(), Ordering::Relaxed);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, build_router()).await;
        });
        WorkspaceFixture {
            address,
            server,
            dir,
            previous_config,
            previous_port,
            client: reqwest::Client::new(),
        }
    }

    #[derive(Debug, Clone)]
    struct ApiEcho {
        base: String,
        hits: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
    }

    impl ApiEcho {
        fn hit_count(&self) -> usize {
            self.hits.lock().expect("hits").len()
        }

        fn last(&self) -> Option<(String, String)> {
            self.hits.lock().expect("hits").last().cloned()
        }
    }

    /// 只监听 127.0.0.1 的最小回显服务：记录原始请求头文本与正文。
    async fn spawn_api_echo(status: u16, body: String, delay_ms: u64) -> ApiEcho {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let hits: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let served = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let hits = served.clone();
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buffer: Vec<u8> = Vec::new();
                    let mut temp = [0u8; 4096];
                    let mut header_end: Option<usize> = None;
                    loop {
                        let n = match socket.read(&mut temp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        buffer.extend_from_slice(&temp[..n]);
                        if header_end.is_none() {
                            header_end = buffer
                                .windows(4)
                                .position(|window| window == b"\r\n\r\n")
                                .map(|index| index + 4);
                        }
                        if let Some(end) = header_end {
                            let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
                            let length = head
                                .lines()
                                .find_map(|line| line.strip_prefix("content-length:"))
                                .and_then(|value| value.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            if buffer.len() >= end + length {
                                break;
                            }
                        }
                        if buffer.len() > 1_000_000 {
                            break;
                        }
                    }
                    if buffer.is_empty() {
                        return;
                    }
                    let text = String::from_utf8_lossy(&buffer).to_string();
                    let (head, request_body) = match text.split_once("\r\n\r\n") {
                        Some((head, body)) => (head.to_string(), body.to_string()),
                        None => (text.clone(), String::new()),
                    };
                    hits.lock().expect("hits").push((head, request_body));
                    if delay_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    }
                    let reason = match status {
                        200 => "OK",
                        404 => "Not Found",
                        500 => "Internal Server Error",
                        _ => "Status",
                    };
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        ApiEcho {
            base: format!("http://127.0.0.1:{port}"),
            hits,
        }
    }

    fn workspace_draft(
        url: &str,
        method: &str,
        headers: &[(&str, &str)],
        body: &str,
        environment_id: Option<&str>,
    ) -> Json {
        let rows: Vec<Json> = headers
            .iter()
            .enumerate()
            .map(|(index, (name, value))| {
                json!({
                    "id": format!("h{index}"),
                    "name": name,
                    "value": value,
                    "enabled": true,
                })
            })
            .collect();
        let body_draft = if body.is_empty() {
            json!({ "kind": "none" })
        } else {
            json!({ "kind": "raw", "text": body })
        };
        json!({
            "schemaVersion": 1,
            "http": {
                "schemaVersion": 1,
                "source": "manual",
                "method": method,
                "url": url,
                "headers": rows,
                "body": body_draft,
                "environmentId": environment_id,
            },
            "precheckEnabled": false,
            "notifyEnabled": false,
        })
    }

    fn seed_workspace_history(
        id: &str,
        created_at: i64,
        outcome: &str,
        pinned: bool,
        source: &str,
        task_id: Option<&str>,
    ) {
        jitter_core::db::insert_request_history_pending(&jitter_core::db::RequestHistoryPending {
            id: id.to_string(),
            attempt_id: format!("seed-attempt-{id}"),
            created_at,
            source: source.to_string(),
            task_id: task_id.map(str::to_string),
            saved_request_id: None,
            name: format!("seed-{id}"),
            method: "GET".to_string(),
            url: format!("http://127.0.0.1:1/seed/{id}"),
            draft_json: "{}".to_string(),
            variable_snapshot_json: "{}".to_string(),
        })
        .expect("seed pending history");
        jitter_core::db::finish_request_history(
            id,
            &jitter_core::db::RequestHistoryFinish {
                finished_at: created_at + 1,
                method: "GET".to_string(),
                url: format!("http://127.0.0.1:1/seed/{id}"),
                status: Some(200),
                duration_ms: Some(4),
                sent: true,
                matched: Some(outcome == "success"),
                skipped: outcome == "skipped",
                outcome: outcome.to_string(),
                error: None,
                draft_json: "{}".to_string(),
                variable_snapshot_json: "{}".to_string(),
                resolved_json: "{}".to_string(),
                summary_json: "{\"matched\":true}".to_string(),
                steps_json: "[]".to_string(),
                response_body: Some(format!("body-{id}")),
                response_headers_json: Some("{}".to_string()),
                request_headers_json: Some("{}".to_string()),
                request_body: None,
                truncated: false,
                body_bytes: 5,
                steps_bytes: 2,
            },
        )
        .expect("seed finished history");
        if pinned {
            jitter_core::db::set_request_history_pinned(id, true, created_at + 2)
                .expect("pin seed history");
        }
    }

    fn test_input_body(name: &str, curl: &str) -> Json {
        json!({
            "name": name,
            "curl": curl,
            "schedule_kind": "interval",
            "interval_seconds": 3600,
        })
    }

    #[tokio::test]
    async fn workspace_parse_preview_and_task_draft_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|_| {}).await;

        // --- 解析：合法 cURL；非法输入仍 200 + errors；缺 curl 400。 ---
        let (status, parsed) = fixture
            .post(
                "/api/requests/parse",
                json!({ "curl": "curl 'http://127.0.0.1:1/users?tag=a&tag=b' -H 'X-Test: 1'" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parsed["draft"]["http"]["method"], "GET");
        assert_eq!(parsed["draft"]["http"]["url"], "http://127.0.0.1:1/users");
        assert_eq!(parsed["draft"]["http"]["query"].as_array().expect("query").len(), 2);
        assert!(parsed["params"].is_array());
        assert!(parsed["warnings"].is_array());
        assert!(parsed["errors"].as_array().expect("errors").is_empty());

        let (status, parsed) = fixture
            .post("/api/requests/parse", json!({ "curl": "curl 'http://127.0.0.1:1/unclosed" }))
            .await;
        assert_eq!(status, StatusCode::OK, "解析错误也必须 HTTP 200 保留原文");
        assert!(!parsed["errors"].as_array().expect("errors").is_empty());
        assert!(parsed["draft"].is_object(), "失败时仍返回可用草稿");

        let (status, _) = fixture.post("/api/requests/parse", json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // --- 环境 + 变量：三级变量与快照回放；预览不写库、不发网络。 ---
        let (status, created) = fixture
            .post("/api/request-environments", json!({ "name": "测试环境" }))
            .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let env_id = created["environment"]["id"].as_str().expect("env id").to_string();
        let (status, _) = fixture
            .put(
                "/api/request-variables",
                json!({ "scope": "global", "variables": [
                    { "name": "baseUrl", "value": "http://127.0.0.1:1", "type": "string" }
                ] }),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = fixture
            .put(
                "/api/request-variables",
                json!({ "scope": "environment", "environmentId": env_id, "variables": [
                    { "name": "token", "value": "env-token", "type": "string" },
                    { "name": "userId", "value": "42", "type": "number" }
                ] }),
            )
            .await;
        assert_eq!(status, StatusCode::OK);

        let draft = workspace_draft(
            "{{baseUrl}}/users/{{userId}}",
            "GET",
            &[("Authorization", "Bearer {{token}}"), ("X-Request", "req-override")],
            "",
            Some(&env_id),
        );
        let (status, preview) = fixture
            .post("/api/requests/preview", json!({ "draft": draft }))
            .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(preview["main"]["url"], "http://127.0.0.1:1/users/42");
        let headers = preview["main"]["headers"].as_array().expect("headers");
        assert!(
            headers
                .iter()
                .any(|row| row["name"] == "Authorization" && row["value"] == "Bearer env-token"),
            "环境变量应展开进请求头：{headers:?}"
        );
        let variables = preview["variables"].as_array().expect("variables");
        assert_eq!(variables.len(), 3, "实际参与解析的变量：baseUrl/token/userId");
        assert!(variables
            .iter()
            .any(|entry| entry["scope"] == "global" && entry["name"] == "baseUrl"));
        assert!(variables
            .iter()
            .any(|entry| entry["scope"] == "environment" && entry["name"] == "token"));
        let snapshot = preview["variableSnapshot"].clone();
        assert_eq!(snapshot["environmentId"], env_id.as_str());
        assert_eq!(snapshot["entries"].as_array().expect("snapshot entries").len(), 3);

        // 快照模式：按当时值回放（token 改成旧值），不读当前库。
        let mut old_snapshot = snapshot.clone();
        for entry in old_snapshot["entries"].as_array_mut().expect("entries") {
            if entry["name"] == "token" {
                entry["value"] = json!("old-token");
            }
        }
        let (status, replayed) = fixture
            .post(
                "/api/requests/preview",
                json!({ "draft": draft, "variableMode": "snapshot", "variableSnapshot": old_snapshot }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{replayed}");
        assert_eq!(replayed["ok"], true);
        let headers = replayed["main"]["headers"].as_array().expect("headers");
        assert!(
            headers.iter().any(|row| row["value"] == "Bearer old-token"),
            "快照模式必须用当时值：{headers:?}"
        );
        // 当前库里的值没有被快照回放改写。
        let (_, current) = fixture
            .get(&format!("/api/request-variables?environmentId={env_id}"))
            .await;
        assert!(current["environment"]
            .as_array()
            .expect("env vars")
            .iter()
            .any(|row| row["name"] == "token" && row["value"] == "env-token"));

        // 缺失变量：HTTP 200，ok=false，errors 有字段定位。
        let broken = workspace_draft("{{baseUrl}}/users/{{missing}}", "GET", &[], "", Some(&env_id));
        let (status, broken_preview) = fixture
            .post("/api/requests/preview", json!({ "draft": broken }))
            .await;
        assert_eq!(status, StatusCode::OK, "{broken_preview}");
        assert_eq!(broken_preview["ok"], false);
        assert!(!broken_preview["errors"].as_array().expect("errors").is_empty());

        // 非法草稿对象：HTTP 200 + errors（不是 500）。
        let (status, bad_preview) = fixture
            .post("/api/requests/preview", json!({ "draft": { "http": 123 } }))
            .await;
        assert_eq!(status, StatusCode::OK, "{bad_preview}");
        assert_eq!(bad_preview["ok"], false);

        // --- 任务草稿：旧任务 → 草稿；不存在 404。 ---
        let (status, created) = fixture
            .post(
                "/api/tasks",
                test_input_body("旧任务", "curl 'http://127.0.0.1:1/legacy' -H 'X-Old: 1'"),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let task_id = created["task"]["id"].as_str().expect("task id").to_string();
        let (status, task_draft) = fixture
            .get(&format!("/api/requests/task-draft/{task_id}"))
            .await;
        assert_eq!(status, StatusCode::OK, "{task_draft}");
        assert_eq!(task_draft["draft"]["http"]["url"], "http://127.0.0.1:1/legacy");
        assert_eq!(task_draft["draft"]["http"]["method"], "GET");
        assert_eq!(task_draft["task"]["id"], task_id.as_str());
        assert_eq!(task_draft["task"]["name"], "旧任务");
        assert_eq!(
            task_draft["task"]["updatedAt"], task_draft["task"]["updated_at"],
            "同时提供 updated_at（契约）与 updatedAt 别名"
        );
        assert!(task_draft["warnings"].is_array());
        let (status, _) = fixture.get("/api/requests/task-draft/no-such-task").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_draft_run_history_idempotency_validation_and_isolation_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|config| {
            config.debug_body_limit_bytes = 64;
            config.log_body_limit_bytes = 100_000;
            config.request_timeout_ms = 5000;
        })
        .await;
        let echo = spawn_api_echo(200, "E".repeat(1000), 0).await;

        // 一个真实任务：草稿试跑带 taskId 只写新历史，不写旧 test_runs / logs。
        let (status, created) = fixture
            .post(
                "/api/tasks",
                test_input_body("回显任务", "curl http://127.0.0.1:1/placeholder"),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let task_id = created["task"]["id"].as_str().expect("task id").to_string();

        // --- 正常草稿试跑：使用 ResolvedRequest，debugBodyLimitBytes=64 截断，写独立历史。 ---
        let target = format!("{}/echo?x=1", echo.base);
        let draft = workspace_draft(
            &target,
            "POST",
            &[("X-Test", "1"), ("Content-Type", "application/json")],
            "{\"hello\":\"world\"}",
            None,
        );
        let (status, run) = fixture
            .post(
                "/api/test/run",
                json!({
                    "mode": "draft",
                    "draft": draft,
                    "attemptId": "att-1",
                    "source": "debug",
                    "name": "回显测试",
                    "taskId": task_id,
                    "savedRequestId": "saved-x",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{run}");
        assert_eq!(run["history_saved"], true, "{run}");
        assert_eq!(run["sent"], true, "{run}");
        assert!(run["test_run_id"].is_null(), "草稿模式不写旧 test_runs：{run}");
        assert!(run.get("duplicate").is_none(), "首次执行不是重复：{run}");
        let history_id = run["history_id"].as_str().expect("history id").to_string();
        assert!(!history_id.is_empty());
        assert_eq!(run["result"]["summary"]["status"], 200, "{run}");
        assert_eq!(run["result"]["summary"]["matched"], true, "{run}");
        let main_step = run["result"]["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .find(|step| step["key"] == "main")
            .expect("main step")
            .clone();
        let main_response = &main_step["response"];
        assert_eq!(main_response["truncated"], true, "草稿模式必须截断：{main_response}");
        assert_eq!(
            main_response["body"].as_str().expect("body").len(),
            64,
            "截断上限取 debugBodyLimitBytes（不是 logBodyLimitBytes=100000）"
        );
        assert_eq!(echo.hit_count(), 1, "主请求只发送一次");
        let (head, request_body) = echo.last().expect("received request");
        assert!(head.starts_with("POST /echo?x=1 HTTP/1.1"), "{head}");
        assert!(head.to_ascii_lowercase().contains("x-test: 1"), "{head}");
        assert_eq!(request_body, "{\"hello\":\"world\"}");

        // 列表只返回摘要（不加载正文/快照/步骤），并带全部分页字段。
        let (status, list) = fixture.get("/api/request-history").await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list["total"], 1);
        assert_eq!(list["page"], 1);
        assert_eq!(list["pageSize"], 20);
        assert_eq!(list["hasMore"], false);
        let summary = &list["items"][0];
        assert_eq!(summary["id"], history_id.as_str());
        assert_eq!(summary["attemptId"], "att-1");
        assert_eq!(summary["source"], "debug");
        assert_eq!(summary["taskId"], task_id.as_str());
        assert_eq!(summary["savedRequestId"], "saved-x");
        assert_eq!(summary["name"], "回显测试");
        assert_eq!(summary["method"], "POST");
        assert_eq!(summary["url"], target.as_str());
        assert_eq!(summary["status"], 200);
        assert_eq!(summary["sent"], true);
        assert_eq!(summary["matched"], true);
        assert_eq!(summary["skipped"], false);
        assert_eq!(summary["outcome"], "success");
        assert_eq!(summary["truncated"], true);
        assert_eq!(summary["bodyBytes"], 64);
        assert!(summary["pinnedAt"].is_null());
        assert!(summary["durationMs"].is_number());
        assert!(summary["finishedAt"].is_number());
        for excluded in [
            "draft", "variableSnapshot", "resolved", "summary", "steps", "responseBody",
            "responseHeaders", "requestHeaders", "requestBody",
        ] {
            assert!(summary.get(excluded).is_none(), "列表摘要不得包含正文/快照字段 {excluded}");
        }

        // 详情才读取完整正文、草稿、步骤与请求头。
        let (status, detail) = fixture.get(&format!("/api/request-history/{history_id}")).await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        let item = &detail["item"];
        assert_eq!(item["id"], history_id.as_str());
        assert_eq!(item["responseBody"].as_str().expect("responseBody").len(), 64);
        assert_eq!(item["draft"]["http"]["url"], target.as_str());
        assert_eq!(item["draft"]["http"]["method"], "POST");
        assert_eq!(item["requestBody"], "{\"hello\":\"world\"}");
        assert_eq!(item["requestHeaders"]["X-Test"], "1");
        assert!(item["responseHeaders"].is_object(), "{item}");
        assert!(item["steps"].is_array());
        assert_eq!(item["summary"]["matched"], true);
        assert_eq!(item["resolved"]["main"]["url"], target.as_str());
        assert!(item["resolved"]["main"]["actualCurl"].as_str().is_some());
        assert!(item["variableSnapshot"].is_object());
        let (status, _) = fixture.get("/api/request-history/no-such-history").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // --- 同一 attemptId 幂等：已完成的直接返回已有结果，不重复发送。 ---
        let other_draft = workspace_draft(
            &format!("{}/should-not-be-sent", echo.base),
            "GET",
            &[],
            "",
            None,
        );
        let (status, duplicate) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": other_draft, "attemptId": "att-1" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{duplicate}");
        assert_eq!(duplicate["duplicate"], true, "{duplicate}");
        assert_eq!(duplicate["duplicate"], true);
        assert_eq!(duplicate["history_id"], history_id.as_str());
        assert_eq!(duplicate["history_saved"], true);
        assert_eq!(duplicate["sent"], true);
        assert_eq!(duplicate["result"]["summary"]["status"], 200);
        assert_eq!(echo.hit_count(), 1, "重复 attemptId 绝不能再次发送");
        let (_, duplicate_detail) =
            fixture.get(&format!("/api/request-history/{history_id}")).await;
        assert_eq!(duplicate_detail["item"]["url"], target.as_str(), "已有快照不得被重复请求覆盖");

        // --- 校验失败也留档（sent=false, outcome=failed），不触发网络。 ---
        let invalid_draft = workspace_draft("", "GET", &[], "", None);
        let (status, failed) = fixture
            .post(
                "/api/test/run",
                json!({
                    "mode": "draft",
                    "draft": invalid_draft,
                    "attemptId": "att-invalid",
                    "name": "无效草稿",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{failed}");
        assert_eq!(failed["history_saved"], true, "{failed}");
        assert_eq!(failed["sent"], false, "{failed}");
        assert!(failed.get("duplicate").is_none());
        let failed_id = failed["history_id"].as_str().expect("failed history id").to_string();
        assert!(!failed_id.is_empty());
        assert!(failed["result"]["summary"]["error"].as_str().is_some(), "{failed}");
        assert_eq!(failed["result"]["steps"][0]["status"], "fail", "{failed}");
        let (status, failed_detail) = fixture.get(&format!("/api/request-history/{failed_id}")).await;
        assert_eq!(status, StatusCode::OK, "{failed_detail}");
        assert_eq!(failed_detail["item"]["outcome"], "failed");
        assert_eq!(failed_detail["item"]["sent"], false);
        assert!(failed_detail["item"]["status"].is_null());
        assert!(failed_detail["item"]["error"].as_str().is_some());
        assert_eq!(echo.hit_count(), 1, "校验失败不得发送");

        // 缺少 draft：同样留一条 failed 历史。
        let (status, no_draft) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "attemptId": "att-nodraft", "name": "缺草稿" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{no_draft}");
        assert_eq!(no_draft["history_saved"], true);
        assert_eq!(no_draft["sent"], false);
        let (_, no_draft_detail) = fixture
            .get(&format!(
                "/api/request-history/{}",
                no_draft["history_id"].as_str().expect("history id")
            ))
            .await;
        assert_eq!(no_draft_detail["item"]["outcome"], "failed");
        assert_eq!(no_draft_detail["item"]["sent"], false);

        // 缺少 attemptId：400，不执行、不产生历史。
        let (status, missing_attempt) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": workspace_draft(&target, "GET", &[], "", None) }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_attempt}");
        assert_eq!(missing_attempt["code"], "INVALID_ATTEMPT_ID");

        // --- 同 attemptId 仍在途：409 ATTEMPT_IN_PROGRESS，不发送。 ---
        jitter_core::db::insert_request_history_pending(&jitter_core::db::RequestHistoryPending {
            id: "inflight-history".to_string(),
            attempt_id: "att-inflight".to_string(),
            created_at: executor::now_ms(),
            source: "debug".to_string(),
            task_id: None,
            saved_request_id: None,
            name: "在途".to_string(),
            method: "GET".to_string(),
            url: target.clone(),
            draft_json: "{}".to_string(),
            variable_snapshot_json: "{}".to_string(),
        })
        .expect("seed in-flight");
        let (status, inflight) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": workspace_draft(&target, "GET", &[], "", None), "attemptId": "att-inflight" }),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{inflight}");
        assert_eq!(inflight["code"], "ATTEMPT_IN_PROGRESS");
        assert_eq!(echo.hit_count(), 1, "在途 attempt 不得重发");

        // --- 旧载荷回归：保持原返回形状与 logBodyLimitBytes（不截断），仍写旧 test_runs。 ---
        let (status, old) = fixture
            .post(
                "/api/test/run",
                json!({
                    "curl": format!("curl -X POST {}/old -H 'X-Old: 1' --data-raw 'legacy'", echo.base),
                    "task_id": task_id,
                    "expect_status": 200,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{old}");
        assert!(old["test_run_id"].is_number(), "旧载荷仍返回 test_run_id：{old}");
        assert!(old.get("history_id").is_none(), "旧载荷不写新历史：{old}");
        assert!(old.get("history_saved").is_none());
        let old_main = old["result"]["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .find(|step| step["key"] == "main")
            .expect("main")
            .clone();
        assert_eq!(old_main["response"]["truncated"], false, "旧载荷仍用 logBodyLimitBytes");
        assert_eq!(old_main["response"]["body"].as_str().expect("body").len(), 1000);
        assert_eq!(echo.hit_count(), 2, "旧载荷照常发送");
        let (old_head, _) = echo.last().expect("old hit");
        assert!(old_head.starts_with("POST /old HTTP/1.1"), "{old_head}");

        // 旧 test_runs 接口仍可读；草稿模式没有写旧 test_runs（只有旧载荷那条）。
        let (status, runs) = fixture
            .get(&format!("/api/tasks/{task_id}/test-runs"))
            .await;
        assert_eq!(status, StatusCode::OK, "{runs}");
        assert_eq!(runs["runs"].as_array().expect("runs").len(), 1, "草稿试跑不写旧 test_runs");
        let run_id = runs["runs"][0]["id"].clone();
        let (status, run_detail) = fixture.get(&format!("/api/test-runs/{}", run_id)).await;
        assert_eq!(status, StatusCode::OK, "{run_detail}");
        assert_eq!(run_detail["run"]["task_id"], task_id.as_str());

        // 旧日志仍为空（旧试跑与草稿试跑都不写 logs）。
        let logs = jitter_core::db::list_log_summaries(
            &task_id,
            10,
            None,
            None,
            jitter_core::db::LogOutcome::All,
        )
        .expect("list logs");
        assert!(logs.is_empty(), "调试试跑绝不能写正式 logs");
        assert_eq!(jitter_core::db::list_test_runs(&task_id, 10).expect("runs").len(), 1);

        // --- 任务历史合并：/api/tasks/:id/request-history 只返回该任务的历史；旧 /test-runs 不变。 ---
        let (status, task_history) = fixture
            .get(&format!("/api/tasks/{task_id}/request-history"))
            .await;
        assert_eq!(status, StatusCode::OK, "{task_history}");
        assert_eq!(task_history["total"], 1, "{task_history}");
        assert_eq!(task_history["items"][0]["attemptId"], "att-1");
        let (_, filtered) = fixture.get(&format!("/api/request-history?taskId={task_id}")).await;
        assert_eq!(filtered["total"], 1);
        let (_, search) = fixture.get("/api/request-history?q=%E5%9B%9E%E6%98%BE").await;
        assert_eq!(search["total"], 1, "q 搜索名称：{search}");
        let (_, by_method) = fixture.get("/api/request-history?method=POST").await;
        assert_eq!(by_method["total"], 1);
        let (_, by_outcome) = fixture.get("/api/request-history?status=failed").await;
        assert_eq!(by_outcome["total"], 2, "status 是 outcome 同义筛选：{by_outcome}");
        let (_, paged) = fixture.get("/api/request-history?page=1&pageSize=2&sort=time").await;
        assert_eq!(paged["items"].as_array().expect("items").len(), 2);
        assert_eq!(paged["hasMore"], true);
        assert_eq!(paged["pageSize"], 2);

        // 历史与旧正式数据完全隔离。
        assert!(jitter_core::db::list_log_summaries(
            &task_id,
            10,
            None,
            None,
            jitter_core::db::LogOutcome::All
        )
        .expect("logs")
        .is_empty());

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_history_pin_delete_cleanup_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|_| {}).await;
        let now = executor::now_ms();
        let old1 = now - 400 * DAY_MS;
        let old2 = old1 + 1000;
        let old_pinned = old1 + 2000;
        let recent1 = now - 2000;
        let recent2 = now - 1000;

        // 正式数据（任务/日志/旧 test_runs），清理历史时绝不能动。
        let (status, created) = fixture
            .post(
                "/api/tasks",
                test_input_body("清理隔离任务", "curl http://127.0.0.1:1/clean"),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let task_id = created["task"]["id"].as_str().expect("task id").to_string();
        jitter_core::db::insert_log(&jitter_core::db::NewLogInput {
            task_id: task_id.clone(),
            executed_at: now,
            request_url: Some("http://127.0.0.1:1/clean".to_string()),
            request_method: Some("GET".to_string()),
            response_status: Some(200),
            kind: Some(jitter_core::types::LogKind::Task),
            ..Default::default()
        })
        .expect("seed log");
        jitter_core::db::insert_test_run(&task_id, true, "{}", "[]", now).expect("seed test run");

        seed_workspace_history("old1", old1, "success", false, "debug", None);
        seed_workspace_history("old2", old2, "success", false, "debug", None);
        seed_workspace_history("old-pinned", old_pinned, "success", true, "debug", None);
        seed_workspace_history("recent1", recent1, "failed", false, "debug", None);
        seed_workspace_history("recent2", recent2, "success", false, "history", None);

        // 默认排序：置顶优先（置顶时间倒序）→ 时间倒序。sort=time 忽略置顶。
        let (status, list) = fixture.get("/api/request-history").await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list["total"], 5);
        let ids = |payload: &Json| -> Vec<String> {
            payload["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|item| item["id"].as_str().unwrap_or_default().to_string())
                .collect()
        };
        assert_eq!(
            ids(&list),
            vec!["old-pinned", "recent2", "recent1", "old2", "old1"],
            "默认排序：置顶优先，再按创建时间倒序"
        );
        let (_, by_time) = fixture.get("/api/request-history?sort=time").await;
        assert_eq!(
            ids(&by_time),
            vec!["recent2", "recent1", "old-pinned", "old2", "old1"],
            "sort=time 忽略置顶，纯按创建时间倒序"
        );
        let (_, pinned_only) = fixture.get("/api/request-history?pinned=true").await;
        assert_eq!(pinned_only["total"], 1);
        assert_eq!(ids(&pinned_only), vec!["old-pinned"]);
        let (_, searched) = fixture.get("/api/request-history?q=old").await;
        assert_eq!(searched["total"], 3, "{searched}");
        let (_, source_filtered) = fixture.get("/api/request-history?source=history").await;
        assert_eq!(ids(&source_filtered), vec!["recent2"]);
        let (_, outcome_filtered) = fixture.get("/api/request-history?outcome=failed").await;
        assert_eq!(ids(&outcome_filtered), vec!["recent1"]);
        let (_, bad_query) = fixture.get("/api/request-history?sort=bogus").await;
        assert_eq!(bad_query["code"], "INVALID_QUERY");
        let (_, bad_page) = fixture.get("/api/request-history?pageSize=abc").await;
        assert_eq!(bad_page["code"], "INVALID_QUERY");
        // page 限 1..=1_000_000：0 / 负数 / 超上限 / 非整数都 400 INVALID_QUERY；上限内极端页返回空页。
        for bad_page in ["0", "-1", "1000001", "9223372036854775807", "abc"] {
            let (status, response) = fixture
                .get(&format!("/api/request-history?page={bad_page}"))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "page={bad_page}: {response}");
            assert_eq!(response["code"], "INVALID_QUERY", "page={bad_page}: {response}");
        }
        let (status, upper_page) = fixture
            .get("/api/request-history?page=1000000&pageSize=100")
            .await;
        assert_eq!(status, StatusCode::OK, "{upper_page}");
        assert!(upper_page["items"].as_array().expect("items").is_empty());
        assert_eq!(upper_page["page"], 1_000_000);
        assert_eq!(upper_page["pageSize"], 100);
        assert_eq!(upper_page["hasMore"], false);
        assert_eq!(upper_page["total"], 5);

        // PATCH：只改置顶元数据，不存在 404 / 缺少 pinned 400 / 其他字段忽略。
        let (status, pinned) = fixture
            .patch("/api/request-history/old2", json!({ "pinned": true, "name": "不应改写" }))
            .await;
        assert_eq!(status, StatusCode::OK, "{pinned}");
        assert!(pinned["item"]["pinnedAt"].is_number(), "{pinned}");
        assert_eq!(pinned["item"]["name"], "seed-old2", "PATCH 不得改写名称/快照");
        let (_, after_pin) = fixture.get("/api/request-history?pinned=true").await;
        assert_eq!(after_pin["total"], 2);
        let (status, unpinned) = fixture
            .patch("/api/request-history/old2", json!({ "pinned": false }))
            .await;
        assert_eq!(status, StatusCode::OK, "{unpinned}");
        assert!(unpinned["item"]["pinnedAt"].is_null());
        let (status, _) = fixture
            .patch("/api/request-history/old2", json!({ "name": "x" }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "缺少 pinned 必须 400");
        let (status, _) = fixture
            .patch("/api/request-history/no-such", json!({ "pinned": true }))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // 清理预览：默认 keepDays=180，未置顶的旧记录进入待删集合，置顶被排除。
        let (status, preview) = fixture.post("/api/request-history/cleanup/preview", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["count"], 2, "{preview}");
        assert_eq!(preview["pinnedExcluded"], 1, "{preview}");
        assert!(preview["bytes"].as_i64().expect("bytes") > 0);
        assert_eq!(preview["oldestCreatedAt"], old1);
        assert_eq!(preview["newestCreatedAt"], old2);
        assert_eq!(preview["scope"]["keepDays"], 180);
        assert_eq!(preview["scope"]["includePinned"], false);
        assert!(
            (preview["scope"]["before"].as_i64().expect("before") - (now - 180 * DAY_MS)).abs() < 10_000,
            "before 应为 now-180d：{preview}"
        );

        let (_, preview_pinned) = fixture
            .post(
                "/api/request-history/cleanup/preview",
                json!({ "keepDays": 180, "includePinned": true }),
            )
            .await;
        assert_eq!(preview_pinned["count"], 3);
        assert_eq!(preview_pinned["pinnedExcluded"], 0);

        // 非法清理参数 → 400。
        for bad in [
            json!({ "keepDays": -1 }),
            json!({ "before": "yesterday" }),
            json!({ "includePinned": "yes" }),
            json!({ "all": 1 }),
        ] {
            let (status, response) = fixture
                .post("/api/request-history/cleanup/preview", bad)
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
            assert_eq!(response["code"], "INVALID_CLEANUP_SCOPE");
        }

        // 实际清理：与预览同口径；置顶保留。
        let (status, cleaned) = fixture
            .post("/api/request-history/cleanup", json!({ "keepDays": 180 }))
            .await;
        assert_eq!(status, StatusCode::OK, "{cleaned}");
        assert_eq!(cleaned["deleted"], preview["count"]);
        assert_eq!(cleaned["bytes"], preview["bytes"]);
        assert_eq!(cleaned["pinnedExcluded"], 1);
        let (_, remaining) = fixture.get("/api/request-history").await;
        assert_eq!(remaining["total"], 3);
        assert_eq!(
            ids(&remaining),
            vec!["old-pinned", "recent2", "recent1"]
        );

        // all:true 清空范围内全部未置顶记录（置顶仍排除）。
        let (_, preview_all) = fixture
            .post("/api/request-history/cleanup/preview", json!({ "all": true }))
            .await;
        assert_eq!(preview_all["count"], 2);
        assert_eq!(preview_all["pinnedExcluded"], 1);
        assert!(preview_all["scope"]["before"].is_null());
        let (_, cleaned_all) = fixture
            .post("/api/request-history/cleanup", json!({ "all": true }))
            .await;
        assert_eq!(cleaned_all["deleted"], 2);
        let (_, remaining) = fixture.get("/api/request-history").await;
        assert_eq!(ids(&remaining), vec!["old-pinned"]);

        // 按来源清理。
        seed_workspace_history("manual-new", now - 1000, "success", false, "manual", None);
        let (_, manual_dry) = fixture
            .post(
                "/api/request-history/cleanup/preview",
                json!({ "source": "manual", "all": true }),
            )
            .await;
        assert_eq!(manual_dry["count"], 1, "source 过滤生效：{manual_dry}");
        let (_, manual_clean) = fixture
            .post(
                "/api/request-history/cleanup",
                json!({ "source": "manual", "all": true }),
            )
            .await;
        assert_eq!(manual_clean["deleted"], 1);

        // 置顶记录：未确认删除 409；显式确认才删。
        let (status, refused) = fixture.delete("/api/request-history/old-pinned").await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "PINNED_CONFIRM_REQUIRED");
        let (_, still_there) = fixture.get("/api/request-history/old-pinned").await;
        assert_eq!(still_there["item"]["id"], "old-pinned");
        let (status, removed) = fixture
            .delete("/api/request-history/old-pinned?confirm_pinned=true")
            .await;
        assert_eq!(status, StatusCode::OK, "{removed}");
        assert_eq!(removed["ok"], true);
        let (status, gone) = fixture.get("/api/request-history/old-pinned").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{gone}");
        let (status, _) = fixture.delete("/api/request-history/old-pinned").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // 清理/删除只动 request_history：正式任务、日志、旧 test_runs 原样保留。
        let (_, task_after) = fixture.get(&format!("/api/tasks/{task_id}")).await;
        assert_eq!(task_after["task"]["name"], "清理隔离任务");
        let logs = jitter_core::db::list_log_summaries(
            &task_id,
            10,
            None,
            None,
            jitter_core::db::LogOutcome::All,
        )
        .expect("logs");
        assert_eq!(logs.len(), 1, "清理调试历史不得删除正式 logs");
        let runs = jitter_core::db::list_test_runs(&task_id, 10).expect("test runs");
        assert_eq!(runs.len(), 1, "清理调试历史不得删除旧 test_runs");
        assert!(jitter_core::db::get_task(&task_id).expect("task").is_some());

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_saved_requests_and_collections_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|_| {}).await;
        let draft = |url: &str| workspace_draft(url, "POST", &[("X-Test", "1")], "{\"a\":1}", None);

        // 初始为空。
        let (status, empty) = fixture.get("/api/request-collections").await;
        assert_eq!(status, StatusCode::OK, "{empty}");
        assert!(empty["collections"].as_array().expect("collections").is_empty());

        // 新建两个分组：按 sort_order ASC、创建时间 ASC 返回；requestCount 实时统计。
        let (status, created) = fixture
            .post("/api/request-collections", json!({ "name": "用户中心" }))
            .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let col_a = created["collection"]["id"].as_str().expect("collection id").to_string();
        assert_eq!(created["collection"]["name"], "用户中心");
        assert_eq!(created["collection"]["sortOrder"], 0);
        assert_eq!(created["collection"]["requestCount"], 0);
        let (_, created) = fixture
            .post("/api/request-collections", json!({ "name": "订单中心" }))
            .await;
        let col_b = created["collection"]["id"].as_str().expect("collection id").to_string();
        let (_, listed) = fixture.get("/api/request-collections").await;
        assert_eq!(
            listed["collections"].as_array().expect("collections").len(),
            2
        );
        assert_eq!(listed["collections"][0]["id"], col_a.as_str());
        assert_eq!(listed["collections"][1]["id"], col_b.as_str());

        // 新建接口：version=1；method/url 取自草稿；draft 原样保留。
        let (status, created) = fixture
            .post(
                "/api/saved-requests",
                json!({ "name": "查询用户", "notes": "用户中心接口", "collectionId": col_a, "draft": draft("http://127.0.0.1:1/users") }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let saved_a = created["item"]["id"].as_str().expect("saved id").to_string();
        assert_eq!(created["item"]["version"], 1);
        assert_eq!(created["item"]["name"], "查询用户");
        assert_eq!(created["item"]["notes"], "用户中心接口");
        assert_eq!(created["item"]["collectionId"], col_a.as_str());
        assert_eq!(created["item"]["method"], "POST");
        assert_eq!(created["item"]["url"], "http://127.0.0.1:1/users");
        assert_eq!(created["item"]["draft"]["http"]["url"], "http://127.0.0.1:1/users");
        assert_eq!(created["item"]["draft"]["http"]["headers"][0]["name"], "X-Test");
        assert!(created["item"]["createdAt"].is_number());

        let (status, created) = fixture
            .post(
                "/api/saved-requests",
                json!({ "name": "未分组接口", "draft": draft("http://127.0.0.1:1/other") }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let saved_b = created["item"]["id"].as_str().expect("saved id").to_string();
        assert!(created["item"]["collectionId"].is_null());
        assert_eq!(created["item"]["notes"], "");

        // 列表筛选/搜索。
        let (_, all) = fixture.get("/api/saved-requests").await;
        assert_eq!(all["items"].as_array().expect("items").len(), 2);
        let (_, in_a) = fixture
            .get(&format!("/api/saved-requests?collectionId={col_a}"))
            .await;
        assert_eq!(in_a["items"].as_array().expect("items").len(), 1);
        assert_eq!(in_a["items"][0]["id"], saved_a.as_str());
        let (_, ungrouped) = fixture.get("/api/saved-requests?collectionId=none").await;
        assert_eq!(ungrouped["items"].as_array().expect("items").len(), 1);
        assert_eq!(ungrouped["items"][0]["id"], saved_b.as_str());
        let (_, searched) = fixture
            .get("/api/saved-requests?q=%E7%94%A8%E6%88%B7")
            .await;
        assert_eq!(searched["items"].as_array().expect("items").len(), 1);
        assert_eq!(searched["items"][0]["id"], saved_a.as_str());
        // 摘要不包含 draft。
        assert!(all["items"][0].get("draft").is_none());

        // 详情包含 draft。
        let (status, detail) = fixture.get(&format!("/api/saved-requests/{saved_a}")).await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(detail["item"]["draft"]["http"]["url"], "http://127.0.0.1:1/users");
        let (status, _) = fixture.get("/api/saved-requests/no-such").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // 版本冲突：旧版本 409 VERSION_CONFLICT + currentVersion + current；不写入。
        let (status, conflict) = fixture
            .put(
                &format!("/api/saved-requests/{saved_a}"),
                json!({ "name": "不应写入", "version": 99 }),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
        assert_eq!(conflict["code"], "VERSION_CONFLICT");
        assert_eq!(conflict["currentVersion"], 1);
        assert_eq!(conflict["current"]["id"], saved_a.as_str());
        assert_eq!(conflict["current"]["name"], "查询用户");
        let (_, unchanged) = fixture.get(&format!("/api/saved-requests/{saved_a}")).await;
        assert_eq!(unchanged["item"]["version"], 1);
        assert_eq!(unchanged["item"]["name"], "查询用户");

        // 缺少 version → 400；不存在的接口 → 404；版本不匹配优先于字段修改。
        let (status, missing_version) = fixture
            .put(&format!("/api/saved-requests/{saved_a}"), json!({ "name": "x" }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_version}");
        assert_eq!(missing_version["code"], "VERSION_REQUIRED");
        let (status, _) = fixture
            .put(
                "/api/saved-requests/no-such",
                json!({ "name": "x", "version": 1 }),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // 正确版本：改名/备注成功，version+1，其余字段不变。
        let (status, updated) = fixture
            .put(
                &format!("/api/saved-requests/{saved_a}"),
                json!({ "name": "查询用户 v2", "notes": "已改名", "version": 1 }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["item"]["version"], 2);
        assert_eq!(updated["item"]["name"], "查询用户 v2");
        assert_eq!(updated["item"]["notes"], "已改名");
        assert_eq!(updated["item"]["collectionId"], col_a.as_str(), "未传 collectionId 保持分组");
        assert_eq!(updated["item"]["url"], "http://127.0.0.1:1/users");

        // 更新 draft：method/url 摘要随草稿变化；collectionId 显式 null 移出分组。
        let (status, updated) = fixture
            .put(
                &format!("/api/saved-requests/{saved_a}"),
                json!({
                    "version": 2,
                    "collectionId": Json::Null,
                    "draft": workspace_draft("http://127.0.0.1:1/users/42?q=1", "PUT", &[("X-New", "2")], "new-body", None),
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["item"]["version"], 3);
        assert!(updated["item"]["collectionId"].is_null());
        assert_eq!(updated["item"]["method"], "PUT");
        assert_eq!(updated["item"]["url"], "http://127.0.0.1:1/users/42?q=1");
        assert_eq!(updated["item"]["draft"]["http"]["method"], "PUT");

        // 校验错误：空名称、非法草稿、不存在的 collection 都 400 且带 code。
        let (status, bad) = fixture
            .post(
                "/api/saved-requests",
                json!({ "name": "  ", "draft": draft("http://127.0.0.1:1/x") }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(bad["code"], "NAME_REQUIRED");
        let (status, bad) = fixture
            .post(
                "/api/saved-requests",
                json!({ "name": "坏草稿", "draft": { "http": 123 } }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(bad["code"], "DRAFT_INVALID");
        let (status, bad) = fixture
            .post(
                "/api/saved-requests",
                json!({ "name": "找不到分组", "collectionId": "missing-col", "draft": draft("http://127.0.0.1:1/x") }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(bad["code"], "COLLECTION_NOT_FOUND");

        // 再建一个留在分组 col_a 的接口，然后删除分组 → 移到未分组。
        let (_, created) = fixture
            .post(
                "/api/saved-requests",
                json!({ "name": "订单查询", "collectionId": col_a, "draft": draft("http://127.0.0.1:1/orders") }),
            )
            .await;
        let saved_c = created["item"]["id"].as_str().expect("saved id").to_string();
        let (_, before_delete) = fixture.get("/api/request-collections").await;
        let col_a_count = before_delete["collections"]
            .as_array()
            .expect("collections")
            .iter()
            .find(|row| row["id"] == col_a.as_str())
            .expect("col_a")
            ["requestCount"]
            .as_i64();
        assert_eq!(col_a_count, Some(1));
        let (status, removed) = fixture.delete(&format!("/api/request-collections/{col_a}")).await;
        assert_eq!(status, StatusCode::OK, "{removed}");
        assert_eq!(removed["ok"], true);
        assert_eq!(removed["movedRequests"], 1);
        let (_, moved) = fixture.get(&format!("/api/saved-requests/{saved_c}")).await;
        assert!(moved["item"]["collectionId"].is_null(), "删除分组后接口移到未分组");
        assert_eq!(moved["item"]["name"], "订单查询");
        assert_eq!(
            moved["item"]["version"], 2,
            "删除分组移动接口时 version=version+1（移动前 1 → 2，与 force 删环境一致）"
        );
        let (status, _) = fixture.delete(&format!("/api/request-collections/{col_a}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = fixture.delete("/api/saved-requests/no-such").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // 修改分组名/排序；删除第二个分组（无接口）→ movedRequests=0。
        let (status, renamed) = fixture
            .put(
                &format!("/api/request-collections/{col_b}"),
                json!({ "name": "订单", "sortOrder": -5 }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{renamed}");
        assert_eq!(renamed["collection"]["name"], "订单");
        assert_eq!(renamed["collection"]["sortOrder"], -5);
        let (_, listed) = fixture.get("/api/request-collections").await;
        assert_eq!(listed["collections"][0]["id"], col_b.as_str(), "sort_order 升序生效");
        let (_, removed) = fixture.delete(&format!("/api/request-collections/{col_b}")).await;
        assert_eq!(removed["movedRequests"], 0);

        // 删除接口；再删 404；分组删除不影响其它接口。
        let (status, removed) = fixture.delete(&format!("/api/saved-requests/{saved_b}")).await;
        assert_eq!(status, StatusCode::OK, "{removed}");
        assert_eq!(removed["ok"], true);
        let (status, _) = fixture.get(&format!("/api/saved-requests/{saved_b}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, still) = fixture.get(&format!("/api/saved-requests/{saved_a}")).await;
        assert_eq!(still["item"]["version"], 3);

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_environments_variables_and_reference_protection_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|_| {}).await;

        // 环境：创建、重名 409、列表计数。
        let (status, created) = fixture
            .post("/api/request-environments", json!({ "name": "测试环境" }))
            .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let env_a = created["environment"]["id"].as_str().expect("env id").to_string();
        assert_eq!(created["environment"]["version"], 1);
        assert_eq!(created["environment"]["variableCount"], 0);
        assert_eq!(created["environment"]["savedRequestCount"], 0);
        let (status, taken) = fixture
            .post("/api/request-environments", json!({ "name": "测试环境" }))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{taken}");
        assert_eq!(taken["code"], "ENVIRONMENT_NAME_TAKEN");
        let (_, created) = fixture
            .post("/api/request-environments", json!({ "name": "生产环境" }))
            .await;
        let env_b = created["environment"]["id"].as_str().expect("env id").to_string();
        let (status, bad_name) = fixture
            .post("/api/request-environments", json!({ "name": "" }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_name}");

        // 环境改名 + 版本校验 + 重名。
        let (status, conflict) = fixture
            .put(
                &format!("/api/request-environments/{env_a}"),
                json!({ "name": "不应写入", "version": 99 }),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
        assert_eq!(conflict["code"], "VERSION_CONFLICT");
        assert_eq!(conflict["currentVersion"], 1);
        assert_eq!(conflict["current"]["name"], "测试环境");
        let (status, renamed) = fixture
            .put(
                &format!("/api/request-environments/{env_a}"),
                json!({ "name": "测试环境 2", "version": 1 }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{renamed}");
        assert_eq!(renamed["environment"]["version"], 2);
        assert_eq!(renamed["environment"]["name"], "测试环境 2");
        let (status, taken) = fixture
            .put(
                &format!("/api/request-environments/{env_a}"),
                json!({ "name": "生产环境", "version": 2 }),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{taken}");
        assert_eq!(taken["code"], "ENVIRONMENT_NAME_TAKEN");
        let (status, _) = fixture
            .put("/api/request-environments/no-such", json!({ "name": "x" }))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // 全局变量：批量保存、保留/生成 id、类型校验、重名校验。
        // 前端现有客户端用 POST 调同一保存入口（PUT 是契约主路径）；这里用 POST 验证别名。
        let (status, saved) = fixture
            .post(
                "/api/request-variables",
                json!({ "scope": "global", "variables": [
                    { "name": "baseUrl", "value": "http://127.0.0.1:1", "type": "string" },
                    { "name": "retries", "value": "3", "type": "number" }
                ] }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let global = saved["variables"].as_array().expect("variables");
        assert_eq!(global.len(), 2);
        let token_id = global[0]["id"].as_str().expect("id").to_string();
        assert_eq!(global[0]["scope"], "global");
        assert!(global[0]["environmentId"].is_null());
        assert_eq!(global[0]["type"], "string");
        assert_eq!(global[1]["type"], "number");
        assert_eq!(global[0]["sortOrder"], 0);
        assert_eq!(global[1]["sortOrder"], 1);

        for (bad, code) in [
            (
                json!([{ "name": "badNum", "value": "abc", "type": "number" }]),
                "VARIABLE_INVALID",
            ),
            (
                json!([{ "name": "badBool", "value": "yes", "type": "boolean" }]),
                "VARIABLE_INVALID",
            ),
            (
                json!([{ "name": "badJson", "value": "{oops", "type": "json" }]),
                "VARIABLE_INVALID",
            ),
            (
                json!([{ "name": "badType", "value": "x", "type": "date" }]),
                "VARIABLE_TYPE_INVALID",
            ),
            (
                json!([{ "name": "dup", "value": "1" }, { "name": "dup", "value": "2" }]),
                "VARIABLE_NAME_DUPLICATE",
            ),
            (
                json!([{ "name": "  ", "value": "1" }]),
                "VARIABLE_NAME_REQUIRED",
            ),
        ] {
            let (status, response) = fixture
                .put("/api/request-variables", json!({ "scope": "global", "variables": bad }))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
            assert_eq!(response["code"], code, "{response}");
        }
        // 非法保存失败后原变量仍完整。
        let (_, after_bad) = fixture.get("/api/request-variables").await;
        assert_eq!(after_bad["global"].as_array().expect("global").len(), 2);
        assert_eq!(after_bad["global"][0]["value"], "http://127.0.0.1:1");
        assert_eq!(after_bad["environment"].as_array().expect("environment").len(), 0);

        // 再保存：保留 id，新增 json 变量，按提交顺序。
        let (status, saved) = fixture
            .put(
                "/api/request-variables",
                json!({ "scope": "global", "variables": [
                    { "id": token_id, "name": "baseUrl", "value": "http://127.0.0.1:2", "type": "string" },
                    { "name": "payload", "value": "{\"a\":1}", "type": "json" },
                    { "name": "flag", "value": "true", "type": "boolean" }
                ] }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let global = saved["variables"].as_array().expect("variables");
        assert_eq!(global.len(), 3);
        assert_eq!(global[0]["id"], token_id.as_str(), "已有 id 保留");
        assert_eq!(global[0]["value"], "http://127.0.0.1:2");
        assert_eq!(global[1]["type"], "json");

        // 环境变量：必须存在环境；全局/环境/同名互不影响。
        let (status, bad) = fixture
            .put(
                "/api/request-variables",
                json!({ "scope": "environment", "environmentId": "no-such-env", "variables": [{ "name": "x", "value": "1" }] }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(bad["code"], "ENVIRONMENT_NOT_FOUND");
        let (status, bad) = fixture
            .put(
                "/api/request-variables",
                json!({ "scope": "environment", "variables": [{ "name": "x", "value": "1" }] }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(bad["code"], "ENVIRONMENT_REQUIRED");
        let (status, saved) = fixture
            .put(
                "/api/request-variables",
                json!({ "scope": "environment", "environmentId": env_a, "variables": [
                    { "name": "token", "value": "env-token", "type": "string" },
                    { "name": "baseUrl", "value": "http://env.example", "type": "string" }
                ] }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let env_vars = saved["variables"].as_array().expect("variables");
        assert_eq!(env_vars.len(), 2);
        assert_eq!(env_vars[0]["scope"], "environment");
        assert_eq!(env_vars[0]["environmentId"], env_a.as_str());
        let (_, saved_b) = fixture
            .put(
                "/api/request-variables",
                json!({ "scope": "environment", "environmentId": env_b, "variables": [{ "name": "token", "value": "b-token" }] }),
            )
            .await;
        assert_eq!(saved_b["variables"].as_array().expect("variables").len(), 1);

        let (_, listed) = fixture
            .get(&format!("/api/request-variables?environmentId={env_a}"))
            .await;
        assert_eq!(listed["global"].as_array().expect("global").len(), 3);
        let env_rows = listed["environment"].as_array().expect("environment");
        assert_eq!(env_rows.len(), 2);
        assert_eq!(env_rows[0]["name"], "token");
        assert_eq!(env_rows[0]["value"], "env-token");
        let (_, listed_none) = fixture.get("/api/request-variables").await;
        assert_eq!(listed_none["environment"].as_array().expect("environment").len(), 0);

        // 引用保护：saved request 草稿引用 env_a。
        let (status, saved_request) = fixture
            .post(
                "/api/saved-requests",
                json!({
                    "name": "引用环境的接口",
                    "draft": workspace_draft("{{baseUrl}}/users", "GET", &[("Authorization", "Bearer {{token}}")], "", Some(&env_a)),
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{saved_request}");
        let saved_id = saved_request["item"]["id"].as_str().expect("saved id").to_string();
        assert_eq!(saved_request["item"]["version"], 1);

        let (_, environments) = fixture.get("/api/request-environments").await;
        let listed_a = environments["environments"]
            .as_array()
            .expect("environments")
            .iter()
            .find(|row| row["id"] == env_a.as_str())
            .expect("env_a")
            .clone();
        assert_eq!(listed_a["savedRequestCount"], 1, "{listed_a}");
        assert_eq!(listed_a["variableCount"], 2, "{listed_a}");

        // 未被引用的 env_b 可直接删除。
        let (status, removed) = fixture.delete(&format!("/api/request-environments/{env_b}")).await;
        assert_eq!(status, StatusCode::OK, "{removed}");
        assert_eq!(removed["ok"], true);
        assert_eq!(removed["affectedRequests"], 0);

        // 被引用的 env_a 未 force → 409 ENVIRONMENT_IN_USE + references；数据不变。
        let (status, refused) = fixture.delete(&format!("/api/request-environments/{env_a}")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "ENVIRONMENT_IN_USE");
        assert_eq!(refused["references"]["savedRequests"], 1);
        let (_, still) = fixture.get(&format!("/api/saved-requests/{saved_id}")).await;
        assert_eq!(still["item"]["version"], 1);
        assert_eq!(still["item"]["draft"]["http"]["environmentId"], env_a.as_str());
        let (_, still_env) = fixture
            .get(&format!("/api/request-variables?environmentId={env_a}"))
            .await;
        assert_eq!(still_env["environment"].as_array().expect("env vars").len(), 2);

        // force 删除：环境变量一并删除；引用接口 environmentId 置 null、version+1；历史快照不动。
        jitter_core::db::insert_request_history_pending(&jitter_core::db::RequestHistoryPending {
            id: "env-snapshot-history".to_string(),
            attempt_id: "env-snapshot-attempt".to_string(),
            created_at: executor::now_ms(),
            source: "debug".to_string(),
            task_id: None,
            saved_request_id: Some(saved_id.clone()),
            name: "环境快照".to_string(),
            method: "GET".to_string(),
            url: "http://env.example/users".to_string(),
            draft_json: "{}".to_string(),
            variable_snapshot_json: "{\"environmentId\":\"snapshot-env\",\"entries\":[{\"scope\":\"environment\",\"scopeId\":\"snapshot-env\",\"name\":\"token\",\"value\":\"old\",\"type\":\"string\"}],\"takenAt\":1}".to_string(),
        })
        .expect("seed history");
        let (status, forced) = fixture
            .delete(&format!("/api/request-environments/{env_a}?force=true"))
            .await;
        assert_eq!(status, StatusCode::OK, "{forced}");
        assert_eq!(forced["ok"], true);
        assert_eq!(forced["affectedRequests"], 1);
        let (_, environments) = fixture.get("/api/request-environments").await;
        assert!(environments["environments"]
            .as_array()
            .expect("environments")
            .iter()
            .all(|row| row["id"] != env_a.as_str()));
        let (_, moved) = fixture.get(&format!("/api/saved-requests/{saved_id}")).await;
        assert_eq!(moved["item"]["version"], 2, "force 删除引用环境时接口 version+1");
        assert!(
            moved["item"]["draft"]["http"]["environmentId"].is_null(),
            "引用环境的草稿 environmentId 置 null：{moved}"
        );
        assert_eq!(moved["item"]["draft"]["http"]["headers"][0]["value"], "Bearer {{token}}", "模板占位符保持不变");
        let (_, vars_after) = fixture
            .get(&format!("/api/request-variables?environmentId={env_a}"))
            .await;
        assert!(vars_after["environment"].as_array().expect("env vars").is_empty());
        assert_eq!(vars_after["global"].as_array().expect("global").len(), 3, "全局变量不受影响");
        let (_, history_after) = fixture
            .get("/api/request-history/env-snapshot-history")
            .await;
        assert_eq!(
            history_after["item"]["variableSnapshot"]["environmentId"],
            "snapshot-env",
            "历史变量快照不因 force 删除环境而改变"
        );
        assert_eq!(
            history_after["item"]["savedRequestId"],
            saved_id.as_str()
        );
        let (status, _) = fixture.delete("/api/request-environments/no-such").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_task_expected_updated_at_and_request_options_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|_| {}).await;
        let create_body = json!({
            "name": "固定值任务",
            "mode": "structured",
            "url": "http://127.0.0.1:1/fixed",
            "method": "POST",
            "headers": { "X-Fixed": "1", "Content-Type": "application/json" },
            "body": "{\"fixed\":true}",
            "request_options": {
                "timeoutMs": 4321,
                "redirect": "manual",
                "insecure": true,
                "proxy": "http://127.0.0.1:9",
                "proxyAuthorization": "Basic abc"
            },
            "precheck_enabled": true,
            "precheck_url": "http://127.0.0.1:1/pre",
            "precheck_method": "GET",
            "precheck_options": { "timeoutMs": 1111 },
            "notify_enabled": true,
            "notify_curl": "curl -X POST http://127.0.0.1:1/notify",
            "notify_options": { "timeoutMs": 2222, "insecure": true },
            "schedule_kind": "interval",
            "interval_seconds": 3600
        });

        // --- 新前端创建：结构化固定值 + request/precheck/notify options，curl_command 为 NULL。 ---
        let (status, created) = fixture.post("/api/tasks", create_body.clone()).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let task = &created["task"];
        let task_id = task["id"].as_str().expect("task id").to_string();
        let t0 = task["updated_at"].as_i64().expect("updated_at");
        assert!(task["curl_command"].is_null(), "structured 模式 curl_command 必须为 NULL：{task}");
        assert_eq!(task["request_url"], "http://127.0.0.1:1/fixed");
        assert_eq!(task["request_method"], "POST");
        let request_options: Json = serde_json::from_str(
            task["request_options"].as_str().expect("request_options text"),
        )
        .expect("request_options json");
        assert_eq!(request_options["timeoutMs"], 4321, "{request_options}");
        assert_eq!(request_options["redirect"], "manual");
        assert_eq!(request_options["insecure"], true);
        assert_eq!(request_options["proxy"], "http://127.0.0.1:9");
        assert_eq!(request_options["proxyAuthorization"], "Basic abc");
        assert_eq!(task["precheck_url"], "http://127.0.0.1:1/pre");
        let precheck_options: Json = serde_json::from_str(
            task["precheck_options"].as_str().expect("precheck_options text"),
        )
        .expect("precheck_options json");
        assert_eq!(precheck_options["timeoutMs"], 1111, "{precheck_options}");
        assert_eq!(task["notify_url"], "http://127.0.0.1:1/notify");
        assert!(task["notify_curl_command"].as_str().is_some());
        let notify_options: Json = serde_json::from_str(
            task["notify_options"].as_str().expect("notify_options text"),
        )
        .expect("notify_options json");
        assert_eq!(notify_options["timeoutMs"], 2222, "{notify_options}");
        assert_eq!(notify_options["insecure"], true);
        assert_eq!(task["precheck_enabled"], 1);
        assert_eq!(task["notify_enabled"], 1);
        assert_eq!(task["interval_seconds"], 3600);

        // 落库字段确实可被正式执行读取（request_options 为 camelCase JSON 字符串）。
        let stored = jitter_core::db::get_task(&task_id).expect("get").expect("task");
        assert!(stored.curl_command.is_none());
        assert!(stored
            .request_options
            .as_deref()
            .unwrap_or_default()
            .contains("\"timeoutMs\":4321"));
        assert!(stored
            .notify_options
            .as_deref()
            .unwrap_or_default()
            .contains("\"timeoutMs\":2222"));

        // --- PUT expected_updated_at：不匹配 → 409 TASK_VERSION_CONFLICT + current；不写入。 ---
        let mut conflict_body = create_body.clone();
        conflict_body["name"] = json!("不应写入");
        conflict_body["expected_updated_at"] = json!(t0 + 12345);
        let (status, conflict) = fixture.put(&format!("/api/tasks/{task_id}"), conflict_body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
        assert_eq!(conflict["code"], "TASK_VERSION_CONFLICT");
        assert_eq!(conflict["current"]["id"], task_id.as_str());
        assert_eq!(conflict["current"]["name"], "固定值任务");
        assert_eq!(conflict["current"]["updated_at"], t0);
        assert_eq!(conflict["current"]["interval_seconds"], 3600);
        let (_, after_conflict) = fixture.get(&format!("/api/tasks/{task_id}")).await;
        assert_eq!(after_conflict["task"]["name"], "固定值任务", "409 后不得有部分写入");
        assert_eq!(after_conflict["task"]["updated_at"], t0);

        // --- PUT 版本匹配 → 200，updated_at 前进；options 随载荷保留并更新。 ---
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let mut ok_body = create_body.clone();
        ok_body["name"] = json!("固定值任务 v2");
        ok_body["expected_updated_at"] = json!(t0);
        ok_body["request_options"]["timeoutMs"] = json!(5555);
        let (status, updated) = fixture.put(&format!("/api/tasks/{task_id}"), ok_body).await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        let t1 = updated["task"]["updated_at"].as_i64().expect("updated_at");
        assert!(t1 > t0, "更新后 updated_at 必须前进（{t0} → {t1}）");
        assert_eq!(updated["task"]["name"], "固定值任务 v2");
        let next_options: Json = serde_json::from_str(
            updated["task"]["request_options"].as_str().expect("request_options"),
        )
        .expect("json");
        assert_eq!(next_options["timeoutMs"], 5555);
        assert_eq!(updated["task"]["interval_seconds"], 3600, "未改动的排期保持");
        assert_eq!(updated["task"]["notify_enabled"], 1);

        // 用旧版本 t0 再 PUT（此时已是 t1）→ 409，current 是 t1 的新值。
        let mut stale_body = create_body.clone();
        stale_body["name"] = json!("过期同步");
        stale_body["expected_updated_at"] = json!(t0);
        let (status, stale) = fixture.put(&format!("/api/tasks/{task_id}"), stale_body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{stale}");
        assert_eq!(stale["code"], "TASK_VERSION_CONFLICT");
        assert_eq!(stale["current"]["updated_at"], t1);
        assert_eq!(stale["current"]["name"], "固定值任务 v2");

        // 不传 expected_updated_at：保持旧客户端行为，直接更新。
        let mut old_style_update = create_body.clone();
        old_style_update["name"] = json!("旧客户端更新");
        let (status, old_updated) = fixture.put(&format!("/api/tasks/{task_id}"), old_style_update).await;
        assert_eq!(status, StatusCode::OK, "{old_updated}");
        assert_eq!(old_updated["task"]["name"], "旧客户端更新");

        // 非法 expected_updated_at → 400；不存在任务 → 404。
        let mut bad_expected = create_body.clone();
        bad_expected["expected_updated_at"] = json!("not-a-number");
        let (status, bad) = fixture.put(&format!("/api/tasks/{task_id}"), bad_expected).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(bad["code"], "INVALID_EXPECTED_UPDATED_AT");
        let mut missing_body = create_body.clone();
        missing_body["expected_updated_at"] = json!(1);
        let (status, _) = fixture.put("/api/tasks/no-such-task", missing_body).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // --- options 校验：非法类型/负超时 → 400 且 field 指向对应字段；旧任务未受影响。 ---
        for (key, value, field) in [
            ("request_options", json!("not-an-object"), "request_options"),
            ("request_options", json!({ "timeoutMs": -1 }), "request_options"),
            ("request_options", json!({ "timeoutMs": "fast" }), "request_options"),
            ("precheck_options", json!([]), "precheck_options"),
            ("notify_options", json!({ "insecure": "yes" }), "notify_options"),
        ] {
            let mut bad_body = create_body.clone();
            bad_body[key] = value;
            let (status, response) = fixture.post("/api/tasks", bad_body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
            assert_eq!(response["field"], field, "{response}");
        }
        let (_, still) = fixture.get(&format!("/api/tasks/{task_id}")).await;
        assert_eq!(still["task"]["name"], "旧客户端更新");

        // --- 旧客户端载荷完全兼容：curl 模式创建/更新，curl_command 保留，不写 options。 ---
        let (status, legacy_created) = fixture
            .post(
                "/api/tasks",
                json!({
                    "name": "旧客户端任务",
                    "curl": "curl 'http://127.0.0.1:1/old' -H 'X-Old: 1'",
                    "schedule_kind": "interval",
                    "interval_seconds": 60
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{legacy_created}");
        let legacy_id = legacy_created["task"]["id"].as_str().expect("legacy id").to_string();
        assert!(legacy_created["task"]["curl_command"].as_str().is_some());
        assert_eq!(legacy_created["task"]["request_url"], "http://127.0.0.1:1/old");
        let legacy_options: Json = serde_json::from_str(
            legacy_created["task"]["request_options"].as_str().expect("options"),
        )
        .expect("json");
        assert!(legacy_options.as_object().expect("object").is_empty(), "旧载荷不写请求选项：{legacy_options}");
        let (status, legacy_updated) = fixture
            .put(
                &format!("/api/tasks/{legacy_id}"),
                json!({
                    "name": "旧客户端任务2",
                    "curl": "curl 'http://127.0.0.1:1/old2'",
                    "schedule_kind": "interval",
                    "interval_seconds": 120
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{legacy_updated}");
        assert_eq!(legacy_updated["task"]["name"], "旧客户端任务2");
        assert_eq!(legacy_updated["task"]["request_url"], "http://127.0.0.1:1/old2");
        assert_eq!(legacy_updated["task"]["interval_seconds"], 120);

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_draft_run_conditions_and_notify_gates_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|config| {
            config.request_timeout_ms = 5000;
        })
        .await;
        let echo = spawn_api_echo(200, "ok".to_string(), 0).await;
        let main_url = format!("{}/main", echo.base);
        let notify_url = format!("{}/notify", echo.base);

        // 普通调试：precheckEnabled=false 时即使 conditions 完全不满足也不执行条件；
        // notifyEnabled=true 但未 sendNotify 时只演练、不真实通知。
        let mut draft = workspace_draft(&main_url, "GET", &[("X-Gate", "1")], "", None);
        draft["conditions"] = json!({
            "weekdays": [0, 1, 2, 3, 4, 5, 6],
            "timeStart": "00:00",
            "timeEnd": "00:01",
            "requireAc": true,
            "requireNetwork": false,
            "ipPattern": "203.0.113.99",
            "dayType": "",
            "expectStatus": "",
            "expr": "{{missing}}",
        });
        draft["notifyEnabled"] = json!(true);
        draft["notify"] = json!({
            "schemaVersion": 1,
            "method": "POST",
            "url": notify_url,
            "headers": [{ "id": "n1", "name": "X-Notify", "value": "1", "enabled": true }],
            "body": { "kind": "raw", "text": "notify-body" },
        });

        let (status, preview_run) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": draft, "attemptId": "att-gate-1", "name": "演练" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{preview_run}");
        assert_eq!(preview_run["sent"], true, "{preview_run}");
        assert_eq!(preview_run["result"]["summary"]["status"], 200, "{preview_run}");
        assert_eq!(
            preview_run["result"]["summary"]["notifySent"], false,
            "未 sendNotify 时不得真实发送通知：{preview_run}"
        );
        assert_eq!(echo.hit_count(), 1, "只发主请求：条件被禁用、通知只演练");
        let (head, _) = echo.last().expect("main hit");
        assert!(head.starts_with("GET /main HTTP/1.1"), "{head}");
        let notify_step = preview_run["result"]["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .find(|step| step["key"] == "notify")
            .expect("notify step")
            .clone();
        assert_eq!(notify_step["status"], "skip");
        let notify_plan = &notify_step["request"];
        assert_eq!(
            notify_plan["url"], notify_url.as_str(),
            "演练展示的是固定通知请求：{notify_step}"
        );

        // sendNotify=true 且 notifyEnabled：主请求 + 真实通知各一次，通知使用固定请求。
        let (status, notified) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": draft, "attemptId": "att-gate-2", "sendNotify": true }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{notified}");
        assert_eq!(notified["sent"], true, "{notified}");
        assert_eq!(notified["result"]["summary"]["notifySent"], true, "{notified}");
        assert_eq!(notified["result"]["summary"]["notifyStatus"], 200, "{notified}");
        assert_eq!(echo.hit_count(), 3, "主请求 + 通知各一次");
        let hits = echo.hits.lock().expect("hits").clone();
        let notify_hit = hits
            .iter()
            .find(|(head, _)| head.starts_with("POST /notify HTTP/1.1"))
            .expect("notify request received");
        assert!(notify_hit.0.to_ascii_lowercase().contains("x-notify: 1"), "{}", notify_hit.0);
        assert_eq!(notify_hit.1, "notify-body");

        // 日志/旧 test_runs 仍为空：调试不写正式记录。
        let log_count: i64 = jitter_core::db::with_connection(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM logs", [], |row| row.get(0))?)
        })
        .expect("count logs");
        assert_eq!(log_count, 0, "调试试跑（含通知）不得写正式 logs");

        // sendNotify=true 但 notifyEnabled=false：没有通知可发，只发主请求。
        let mut no_notify = draft.clone();
        no_notify["notifyEnabled"] = json!(false);
        let (status, not_notified) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": no_notify, "attemptId": "att-gate-3", "sendNotify": true }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{not_notified}");
        assert_eq!(not_notified["result"]["summary"]["notifySent"], false);
        assert_eq!(echo.hit_count(), 4, "notifyEnabled=false 时不发送通知");

        // 启用前置条件：使用固定的 precheck 请求；403 未命中 → 跳过主请求、sent=false、outcome=skipped。
        let guard = spawn_api_echo(403, "denied".to_string(), 0).await;
        let mut guarded = workspace_draft(&main_url, "GET", &[], "", None);
        guarded["precheckEnabled"] = json!(true);
        guarded["precheck"] = json!({
            "schemaVersion": 1,
            "method": "GET",
            "url": format!("{}/guard", guard.base),
        });
        guarded["conditions"] = json!({ "expectStatus": "200" });
        let (status, gated) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": guarded, "attemptId": "att-gate-precheck" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{gated}");
        assert_eq!(gated["result"]["summary"]["skipped"], true, "{gated}");
        assert_eq!(gated["sent"], false, "前置跳过时 sent 必须为 false：{gated}");
        assert_eq!(guard.hit_count(), 1, "固定前置请求必须执行");
        assert_eq!(echo.hit_count(), 4, "前置未通过时不得发送主请求");
        let gated_id = gated["history_id"].as_str().expect("history id");
        let (_, gated_detail) = fixture.get(&format!("/api/request-history/{gated_id}")).await;
        assert_eq!(gated_detail["item"]["outcome"], "skipped", "{gated_detail}");
        assert_eq!(gated_detail["item"]["sent"], false);
        assert_eq!(gated_detail["item"]["skipped"], true);

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_draft_history_write_failure_keeps_result_and_never_resends() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|config| {
            config.request_timeout_ms = 5000;
        })
        .await;
        let echo = spawn_api_echo(200, "ok".to_string(), 0).await;
        let target = format!("{}/echo", echo.base);
        let draft = workspace_draft(&target, "GET", &[("X-Fail", "1")], "", None);

        // 1) 占位插入失败：仍发送一次、返回 history_saved=false 与明确错误，HTTP 200。
        jitter_core::db::with_connection(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_history_insert BEFORE INSERT ON request_history
                 BEGIN SELECT RAISE(ABORT, 'synthetic history insert failure'); END;",
            )?;
            Ok(())
        })
        .expect("create insert failure trigger");
        let (status, no_placeholder) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": draft, "attemptId": "att-placeholder-fail" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{no_placeholder}");
        assert_eq!(no_placeholder["history_saved"], false, "{no_placeholder}");
        assert_eq!(no_placeholder["sent"], true, "已发出主请求必须明确 sent=true：{no_placeholder}");
        assert_eq!(no_placeholder["history_id"], "", "无占位记录时 history_id 为空串");
        assert!(
            no_placeholder["history_error"].as_str().unwrap_or_default().contains("历史"),
            "{no_placeholder}"
        );
        assert_eq!(no_placeholder["result"]["summary"]["status"], 200, "结果必须保留：{no_placeholder}");
        assert_eq!(echo.hit_count(), 1, "留档失败不得自动重发（只发送一次）");
        jitter_core::db::with_connection(|conn| {
            conn.execute_batch("DROP TRIGGER fail_history_insert;")?;
            Ok(())
        })
        .expect("drop insert trigger");

        // 2) 收尾写入失败：占位记录保留为 pending；HTTP 200 + result 保留 + sent=true。
        jitter_core::db::with_connection(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_history_finish BEFORE UPDATE ON request_history
                 WHEN NEW.finished_at IS NOT NULL
                 BEGIN SELECT RAISE(ABORT, 'synthetic history finish failure'); END;",
            )?;
            Ok(())
        })
        .expect("create finish failure trigger");
        let (status, unsaved) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": draft, "attemptId": "att-finish-fail", "name": "留档失败" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{unsaved}");
        assert_eq!(unsaved["history_saved"], false, "{unsaved}");
        assert_eq!(unsaved["sent"], true, "{unsaved}");
        let unsaved_id = unsaved["history_id"].as_str().expect("history id").to_string();
        assert!(!unsaved_id.is_empty(), "占位记录存在时仍返回 history_id");
        assert!(
            unsaved["history_error"].as_str().unwrap_or_default().contains("保存调试历史失败"),
            "{unsaved}"
        );
        assert_eq!(unsaved["result"]["summary"]["status"], 200, "留档失败不得丢结果：{unsaved}");
        assert_eq!(echo.hit_count(), 2, "留档失败不得回滚/重发已发出的请求");
        let (_, pending) = fixture.get(&format!("/api/request-history/{unsaved_id}")).await;
        assert!(pending["item"]["finishedAt"].is_null(), "{pending}");
        assert_eq!(pending["item"]["outcome"], "pending");
        jitter_core::db::with_connection(|conn| {
            conn.execute_batch("DROP TRIGGER fail_history_finish;")?;
            Ok(())
        })
        .expect("drop finish trigger");

        // 3) 模拟重启：pending 记录被标 interrupted（不自动补发）；同 attemptId 重试返回
        //    409 ATTEMPT_INTERRUPTED（不能把空 summary 伪装成已完成 duplicate），需换新 attemptId。
        let db_path = fixture.dir.join("app.db").to_string_lossy().to_string();
        jitter_core::db::close_db();
        jitter_core::db::init_db(Some(&db_path)).expect("restart after crash");
        let (_, recovered) = fixture.get(&format!("/api/request-history/{unsaved_id}")).await;
        assert_eq!(recovered["item"]["outcome"], "interrupted", "{recovered}");
        assert_eq!(recovered["item"]["sent"], false);
        assert_eq!(
            recovered["item"]["error"],
            "程序异常退出，结果未知；不会自动补发"
        );
        let (status, retry) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": draft, "attemptId": "att-finish-fail" }),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "中断的 attempt 不得再返回「成功 duplicate」：{retry}");
        assert_eq!(retry["code"], "ATTEMPT_INTERRUPTED", "{retry}");
        assert_eq!(retry["attemptId"], "att-finish-fail");
        assert_eq!(retry["history_id"], unsaved_id.as_str());
        assert_eq!(retry["outcome"], "interrupted");
        assert_eq!(retry["sent"], false);
        assert!(retry["error"].as_str().unwrap_or_default().contains("新的 attemptId"), "{retry}");
        assert_eq!(echo.hit_count(), 2, "已中断的 attempt 不得自动补发或重复发送");
        assert!(retry.get("result").is_none(), "不得伪造空 summary 的成功结果：{retry}");
        let (_, still_interrupted) = fixture.get(&format!("/api/request-history/{unsaved_id}")).await;
        assert_eq!(still_interrupted["item"]["outcome"], "interrupted", "重试不得改写已中断历史");
        assert!(still_interrupted["item"]["finishedAt"].is_number());

        // 换新 attemptId 才能重试：正常发送一次并生成新历史。
        let (status, fresh_retry) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": draft, "attemptId": "att-finish-fail-retry" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{fresh_retry}");
        assert_eq!(fresh_retry["sent"], true, "{fresh_retry}");
        assert_eq!(fresh_retry["history_saved"], true, "{fresh_retry}");
        assert_eq!(echo.hit_count(), 3, "新 attemptId 正常发送一次");
        assert_ne!(
            fresh_retry["history_id"].as_str().expect("new history id"),
            unsaved_id.as_str(),
            "新 attemptId 生成新历史，不覆盖中断记录"
        );

        // 4) 已完成但 summary 缺失/损坏的记录：同样不能冒充可复用的已完成结果。
        let empty_summary_id = "history-empty-summary";
        jitter_core::db::insert_request_history_pending(&jitter_core::db::RequestHistoryPending {
            id: empty_summary_id.to_string(),
            attempt_id: "att-empty-summary".to_string(),
            created_at: executor::now_ms(),
            source: "debug".to_string(),
            task_id: None,
            saved_request_id: None,
            name: "空摘要".to_string(),
            method: "GET".to_string(),
            url: target.clone(),
            draft_json: "{}".to_string(),
            variable_snapshot_json: "{}".to_string(),
        })
        .expect("seed empty summary history");
        jitter_core::db::finish_request_history(
            empty_summary_id,
            &jitter_core::db::RequestHistoryFinish {
                finished_at: executor::now_ms(),
                method: "GET".to_string(),
                url: target.clone(),
                status: Some(200),
                duration_ms: Some(1),
                sent: true,
                matched: Some(true),
                skipped: false,
                outcome: "success".to_string(),
                error: None,
                draft_json: "{}".to_string(),
                variable_snapshot_json: "{}".to_string(),
                resolved_json: "{}".to_string(),
                summary_json: "{}".to_string(),
                steps_json: "[]".to_string(),
                response_body: None,
                response_headers_json: None,
                request_headers_json: None,
                request_body: None,
                truncated: false,
                body_bytes: 0,
                steps_bytes: 2,
            },
        )
        .expect("seed empty summary finish");
        let (status, empty_retry) = fixture
            .post(
                "/api/test/run",
                json!({ "mode": "draft", "draft": draft, "attemptId": "att-empty-summary" }),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{empty_retry}");
        assert_eq!(empty_retry["code"], "ATTEMPT_INTERRUPTED", "{empty_retry}");
        assert_eq!(empty_retry["history_id"], empty_summary_id);
        assert!(empty_retry["error"].as_str().unwrap_or_default().contains("缺失"), "{empty_retry}");
        assert_eq!(echo.hit_count(), 3, "结果缺失的 attempt 同样不得自动重发");

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_history_pending_is_protected_from_cleanup_and_delete_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|_| {}).await;
        let now = executor::now_ms();
        let old = now - 500 * DAY_MS;

        // 在途 pending（旧时间，命中任何时间/全量清理条件）+ 已完成旧记录。
        jitter_core::db::insert_request_history_pending(&jitter_core::db::RequestHistoryPending {
            id: "pending-protected".to_string(),
            attempt_id: "att-pending-protected".to_string(),
            created_at: old,
            source: "debug".to_string(),
            task_id: None,
            saved_request_id: None,
            name: "在途请求".to_string(),
            method: "GET".to_string(),
            url: "http://127.0.0.1:1/inflight".to_string(),
            draft_json: "{}".to_string(),
            variable_snapshot_json: "{}".to_string(),
        })
        .expect("seed pending");
        seed_workspace_history("finished-old", old + 10, "success", false, "debug", None);

        // 预览：pending 不计入 count / pinnedExcluded（既非待删，也非置顶排除）。
        let (status, preview) = fixture
            .post(
                "/api/request-history/cleanup/preview",
                json!({ "all": true, "includePinned": true }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["count"], 1, "pending 不进入清理范围：{preview}");
        assert_eq!(preview["pinnedExcluded"], 0);
        assert_eq!(preview["oldestCreatedAt"], old + 10);
        let (_, preview_default) = fixture.post("/api/request-history/cleanup/preview", json!({})).await;
        assert_eq!(preview_default["count"], 1, "默认 keepDays 口径同样排除 pending：{preview_default}");
        assert_eq!(preview_default["pinnedExcluded"], 0);

        // 单条 DELETE 碰到 pending：409 ATTEMPT_IN_PROGRESS，记录仍在。
        let (status, refused) = fixture.delete("/api/request-history/pending-protected").await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "ATTEMPT_IN_PROGRESS");
        let (status, pending_detail) = fixture.get("/api/request-history/pending-protected").await;
        assert_eq!(status, StatusCode::OK, "{pending_detail}");
        assert_eq!(pending_detail["item"]["outcome"], "pending");
        assert!(pending_detail["item"]["finishedAt"].is_null());

        // 清理（all + includePinned）只删已完成旧记录；pending 保留。
        let (status, cleaned) = fixture
            .post(
                "/api/request-history/cleanup",
                json!({ "all": true, "includePinned": true }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{cleaned}");
        assert_eq!(cleaned["deleted"], 1);
        assert_eq!(cleaned["pinnedExcluded"], 0);
        let (status, _) = fixture.get("/api/request-history/pending-protected").await;
        assert_eq!(status, StatusCode::OK, "pending 不得被清理");
        let (old_status, old_gone) = fixture.get("/api/request-history/finished-old").await;
        assert_eq!(old_status, StatusCode::NOT_FOUND, "已完成旧记录应已被清理：{old_gone}");

        // 在途记录收尾仍能正常留档（占位没被清理）；完成后恢复常规删除规则。
        jitter_core::db::finish_request_history(
            "pending-protected",
            &jitter_core::db::RequestHistoryFinish {
                finished_at: executor::now_ms(),
                method: "GET".to_string(),
                url: "http://127.0.0.1:1/inflight".to_string(),
                status: Some(200),
                duration_ms: Some(5),
                sent: true,
                matched: Some(true),
                skipped: false,
                outcome: "success".to_string(),
                error: None,
                draft_json: "{}".to_string(),
                variable_snapshot_json: "{}".to_string(),
                resolved_json: "{}".to_string(),
                summary_json: "{\"matched\":true}".to_string(),
                steps_json: "[]".to_string(),
                response_body: Some("ok".to_string()),
                response_headers_json: None,
                request_headers_json: None,
                request_body: None,
                truncated: false,
                body_bytes: 2,
                steps_bytes: 2,
            },
        )
        .expect("finish pending after cleanup");
        let (_, finished) = fixture.get("/api/request-history/pending-protected").await;
        assert_eq!(finished["item"]["outcome"], "success", "占位未被清理，收尾必须成功：{finished}");
        let (status, deleted) = fixture.delete("/api/request-history/pending-protected").await;
        assert_eq!(status, StatusCode::OK, "{deleted}");
        assert_eq!(deleted["ok"], true);
        let (status, _) = fixture.get("/api/request-history/pending-protected").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_task_scheduler_writeback_and_updated_at_monotonic_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|_| {}).await;
        // 本测试必须让调度器真实运行（不先 stop）：schedule_new_task 会写回 next_run_at/updated_at。
        scheduler::start().await.expect("start scheduler");

        // 创建：响应必须在 schedule_new_task 写回之后回读当前 DB 版本。
        let (status, created) = fixture
            .post(
                "/api/tasks",
                test_input_body("调度回读", "curl http://127.0.0.1:1/echo"),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let task_id = created["task"]["id"].as_str().expect("task id").to_string();
        let t_created = created["task"]["updated_at"].as_i64().expect("created updated_at");
        let db_created = jitter_core::db::get_task(&task_id).expect("read").expect("task exists");
        assert_eq!(
            t_created, db_created.updated_at,
            "创建响应 updated_at 必须等于调度器写回后的 DB 当前版本"
        );
        assert_eq!(
            created["task"]["next_run_at"].as_i64(),
            db_created.next_run_at,
            "创建响应 next_run_at 必须等于 DB 当前值"
        );
        assert!(db_created.next_run_at.is_some(), "调度器应已写回 next_run_at");

        // 用创建响应里的 updated_at 立刻 PUT：不得立刻冲突（B3）。
        let mut body = test_input_body("调度回读 v2", "curl http://127.0.0.1:1/echo2");
        body["expected_updated_at"] = json!(t_created);
        let (status, updated) = fixture.put(&format!("/api/tasks/{task_id}"), body).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "用创建响应的 updated_at 立刻同步不得冲突：{updated}"
        );
        let t_put = updated["task"]["updated_at"].as_i64().expect("put updated_at");
        assert!(
            t_put > t_created,
            "PUT 响应 updated_at 必须严格递增（{t_created} → {t_put}）"
        );
        let db_after_put = jitter_core::db::get_task(&task_id).expect("read").expect("task exists");
        assert_eq!(
            t_put, db_after_put.updated_at,
            "PUT 响应 updated_at 必须等于调度器写回后的 DB 当前版本"
        );
        assert_eq!(
            updated["task"]["next_run_at"].as_i64(),
            db_after_put.next_run_at,
            "PUT 响应 next_run_at 必须等于 DB 当前值"
        );
        assert!(db_after_put.next_run_at.is_some());

        // 再用上一次 PUT 响应的 updated_at 立刻 PUT：同样不得冲突且继续严格递增。
        let mut body2 = test_input_body("调度回读 v3", "curl http://127.0.0.1:1/echo3");
        body2["expected_updated_at"] = json!(t_put);
        let (status, updated2) = fixture.put(&format!("/api/tasks/{task_id}"), body2).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "连续 PUT 使用上次响应版本不得冲突：{updated2}"
        );
        let t_put2 = updated2["task"]["updated_at"].as_i64().expect("put2 updated_at");
        assert!(t_put2 > t_put, "连续 PUT 的 updated_at 必须严格递增（{t_put} → {t_put2}）");
        let db_after_put2 = jitter_core::db::get_task(&task_id).expect("read").expect("task exists");
        assert_eq!(t_put2, db_after_put2.updated_at);
        assert_eq!(
            updated2["task"]["next_run_at"].as_i64(),
            db_after_put2.next_run_at
        );

        // 用旧版本 PUT：409 TASK_VERSION_CONFLICT，current 必须是调度器写回后的最新版本；不发生写入。
        let mut stale = test_input_body("过期同步", "curl http://127.0.0.1:1/stale");
        stale["expected_updated_at"] = json!(t_created);
        let (status, conflict) = fixture.put(&format!("/api/tasks/{task_id}"), stale).await;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
        assert_eq!(conflict["code"], "TASK_VERSION_CONFLICT");
        assert_eq!(
            conflict["current"]["updated_at"], t_put2,
            "current 必须是调度器写回后的最新版本"
        );
        assert_eq!(conflict["current"]["name"], "调度回读 v3");
        let (_, after_conflict) = fixture.get(&format!("/api/tasks/{task_id}")).await;
        assert_eq!(after_conflict["task"]["updated_at"], t_put2, "冲突后不得改写 updated_at");
        assert_eq!(after_conflict["task"]["name"], "调度回读 v3", "冲突后不得有部分写入");

        fixture.finish().await;
    }

    #[tokio::test]
    async fn workspace_saved_request_environment_reference_api() {
        let _serial = TEST_CONFIG_LOCK.lock().await;
        let fixture = workspace_fixture(|_| {}).await;
        let env_draft = |env: Option<&str>, url: &str| workspace_draft(url, "GET", &[], "", env);

        let (_, created_env) = fixture
            .post("/api/request-environments", json!({ "name": "引用环境" }))
            .await;
        let env_id = created_env["environment"]["id"].as_str().expect("env id").to_string();

        // 创建：draft 引用不存在环境 → 400 ENVIRONMENT_NOT_FOUND，field 指向草稿环境引用，不落库。
        let (status, bad) = fixture
            .post(
                "/api/saved-requests",
                json!({ "name": "坏环境", "draft": env_draft(Some("env-missing"), "http://127.0.0.1:1/users") }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(bad["code"], "ENVIRONMENT_NOT_FOUND");
        assert_eq!(bad["field"], "draft.http.environmentId");
        let (_, listed) = fixture.get("/api/saved-requests").await;
        assert!(
            listed["items"].as_array().expect("items").is_empty(),
            "被拒绝的创建不得落库：{listed}"
        );

        // 引用现存环境：允许创建。
        let (status, ok) = fixture
            .post(
                "/api/saved-requests",
                json!({ "name": "引用环境", "draft": env_draft(Some(&env_id), "{{baseUrl}}/users") }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{ok}");
        let saved_id = ok["item"]["id"].as_str().expect("saved id").to_string();
        assert_eq!(ok["item"]["version"], 1);

        // 更新：新草稿引用不存在环境 → 400，版本/草稿不变。
        let (status, bad_update) = fixture
            .put(
                &format!("/api/saved-requests/{saved_id}"),
                json!({ "version": 1, "draft": env_draft(Some("env-missing"), "http://127.0.0.1:1/other") }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_update}");
        assert_eq!(bad_update["code"], "ENVIRONMENT_NOT_FOUND");
        assert_eq!(bad_update["field"], "draft.http.environmentId");
        let (_, unchanged) = fixture.get(&format!("/api/saved-requests/{saved_id}")).await;
        assert_eq!(unchanged["item"]["version"], 1, "被拒绝的更新不得 bump version");
        assert_eq!(unchanged["item"]["draft"]["http"]["environmentId"], env_id.as_str());

        // 环境被 force 删除：引用草稿置空、version+1。
        let (status, forced) = fixture
            .delete(&format!("/api/request-environments/{env_id}?force=true"))
            .await;
        assert_eq!(status, StatusCode::OK, "{forced}");
        assert_eq!(forced["affectedRequests"], 1);
        let (_, after_delete) = fixture.get(&format!("/api/saved-requests/{saved_id}")).await;
        assert_eq!(after_delete["item"]["version"], 2);
        assert!(after_delete["item"]["draft"]["http"]["environmentId"].is_null());

        // 删除后再用旧环境 id 保存 → 400 ENVIRONMENT_NOT_FOUND（不允许悬挂引用/静默回退全局变量）。
        let (status, stale) = fixture
            .put(
                &format!("/api/saved-requests/{saved_id}"),
                json!({ "version": 2, "draft": env_draft(Some(&env_id), "{{baseUrl}}/users") }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{stale}");
        assert_eq!(stale["code"], "ENVIRONMENT_NOT_FOUND");
        let (_, still) = fixture.get(&format!("/api/saved-requests/{saved_id}")).await;
        assert_eq!(still["item"]["version"], 2);
        assert!(still["item"]["draft"]["http"]["environmentId"].is_null());

        // 并发删除环境 vs 保存引用：两种先后顺序都只能得到一致结果（不产生悬挂引用）。
        let (_, created_env) = fixture
            .post("/api/request-environments", json!({ "name": "并发环境" }))
            .await;
        let race_env = created_env["environment"]["id"].as_str().expect("race env id").to_string();
        let (_, race_saved) = fixture
            .post(
                "/api/saved-requests",
                json!({ "name": "并发接口", "draft": env_draft(None, "http://127.0.0.1:1/race") }),
            )
            .await;
        let race_saved_id = race_saved["item"]["id"].as_str().expect("race saved id").to_string();
        let race_saved_path = format!("/api/saved-requests/{race_saved_id}");
        let race_env_delete_path = format!("/api/request-environments/{race_env}?force=true");
        let put_future = fixture.put(
            &race_saved_path,
            json!({ "version": 1, "draft": env_draft(Some(&race_env), "{{baseUrl}}/race") }),
        );
        let delete_future = fixture.delete(&race_env_delete_path);
        let ((put_status, put_body), (delete_status, delete_body)) = tokio::join!(put_future, delete_future);
        assert_eq!(delete_status, StatusCode::OK, "force 删除应成功：{delete_body}");
        let (_, race_final) = fixture.get(&format!("/api/saved-requests/{race_saved_id}")).await;
        if put_status == StatusCode::OK {
            assert_eq!(put_body["item"]["version"], 2, "保存先成功（草稿引用 race_env）：{put_body}");
            assert_eq!(
                race_final["item"]["version"], 3,
                "随后 force 删除应清空引用并 bump version：{race_final}"
            );
            assert!(race_final["item"]["draft"]["http"]["environmentId"].is_null(), "最终不得悬挂环境引用：{race_final}");
        } else {
            assert_eq!(put_status, StatusCode::BAD_REQUEST, "删除先发生时应返回 400：{put_body}");
            assert_eq!(put_body["code"], "ENVIRONMENT_NOT_FOUND");
            assert_eq!(race_final["item"]["version"], 1, "被拒绝保存不得 bump version：{race_final}");
            assert!(race_final["item"]["draft"]["http"]["environmentId"].is_null());
        }
        let (_, envs) = fixture.get("/api/request-environments").await;
        assert!(
            envs["environments"]
                .as_array()
                .expect("envs")
                .iter()
                .all(|environment| environment["id"] != race_env.as_str()),
            "race 环境应已删除：{envs}"
        );

        fixture.finish().await;
    }
}
