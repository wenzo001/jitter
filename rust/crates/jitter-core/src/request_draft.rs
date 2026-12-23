//! 请求草稿（RequestDraft）的纯逻辑：跨端模型、cURL 导入、变量展开、预览与导出。
//!
//! 设计约束（见 `docs/design/2026-12-21-api-debug-workspace.md` 与 `.tmp/workspace-contract.md`）：
//! - 这里的函数都是纯函数：不访问数据库、不发网络请求、不执行 shell、不读文件、不展开系统环境变量。
//! - 预览描述应用侧最终配置：Header 已按旧 `curl_parser` 的合并规则处理，隐式补充项在
//!   `headerPlan` 中标记；不会宣称能看见 HTTP 库在传输时追加的全部字节。
//! - cURL 导出（模板 / 实际）保证再导入后的有效请求语义一致；无法无损表达时通过 warnings 明示。
//! - 变量占位符 `{{name}}` 按目标字段编码一次；`\{{` 表示字面 `{{`。

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::curl_parser::{
    basic_auth, classify_long_option, classify_short_option, encode_uri_component,
    long_option_takes_value, parse_header_line, parse_seconds, reject_flag, reject_message,
    short_option_takes_value, tokenize_curl, validate_method, validate_protocol_list, validate_proxy,
    validate_url, HeaderEntry, ParamClass, MULTIPLE_URL_ERROR, SINGLE_VALUE_HEADERS,
};
use crate::db::TaskRow;
use crate::types::{JsonMap, RedirectMode, RequestOptions, RequestSpec};

// ---------------------------------------------------------------------------
// 枚举
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DraftSource {
    Curl,
    Manual,
    History,
    Saved,
    Task,
    Debug,
    #[serde(other)]
    Unknown,
}

impl Default for DraftSource {
    fn default() -> Self {
        DraftSource::Manual
    }
}

impl DraftSource {
    pub fn as_str(self) -> &'static str {
        match self {
            DraftSource::Curl => "curl",
            DraftSource::Manual => "manual",
            DraftSource::History => "history",
            DraftSource::Saved => "saved",
            DraftSource::Task => "task",
            DraftSource::Debug => "debug",
            DraftSource::Unknown => "manual",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorMode {
    Params,
    Curl,
    #[serde(other)]
    Unknown,
}

impl Default for EditorMode {
    fn default() -> Self {
        EditorMode::Params
    }
}

impl EditorMode {
    pub fn as_str(self) -> &'static str {
        match self {
            EditorMode::Curl => "curl",
            EditorMode::Params | EditorMode::Unknown => "params",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthKind {
    None,
    Bearer,
    Basic,
    Custom,
    #[serde(other)]
    Unknown,
}

impl Default for AuthKind {
    fn default() -> Self {
        AuthKind::None
    }
}

impl AuthKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthKind::None | AuthKind::Unknown => "none",
            AuthKind::Bearer => "bearer",
            AuthKind::Basic => "basic",
            AuthKind::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyKind {
    None,
    Json,
    Raw,
    Form,
    #[serde(other)]
    Unknown,
}

impl Default for BodyKind {
    fn default() -> Self {
        BodyKind::None
    }
}

impl BodyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BodyKind::None | BodyKind::Unknown => "none",
            BodyKind::Json => "json",
            BodyKind::Raw => "raw",
            BodyKind::Form => "form",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VariableType {
    String,
    Number,
    Boolean,
    Json,
    #[serde(other)]
    Unknown,
}

impl Default for VariableType {
    fn default() -> Self {
        VariableType::String
    }
}

impl VariableType {
    pub fn as_str(self) -> &'static str {
        match self {
            VariableType::Number => "number",
            VariableType::Boolean => "boolean",
            VariableType::Json => "json",
            VariableType::String | VariableType::Unknown => "string",
        }
    }
}

impl FromStr for VariableType {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "string" => Ok(VariableType::String),
            "number" => Ok(VariableType::Number),
            "boolean" => Ok(VariableType::Boolean),
            "json" => Ok(VariableType::Json),
            other => Err(format!(
                "未知变量类型: {other}（仅支持 string/number/boolean/json）"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VariableScope {
    Global,
    Environment,
    Request,
    #[serde(other)]
    Unknown,
}

impl Default for VariableScope {
    fn default() -> Self {
        VariableScope::Global
    }
}

impl VariableScope {
    pub fn as_str(self) -> &'static str {
        match self {
            VariableScope::Global => "global",
            VariableScope::Environment => "environment",
            VariableScope::Request => "request",
            VariableScope::Unknown => "global",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CurlParamKind {
    Applied,
    Ignored,
    Rejected,
    #[serde(other)]
    Unknown,
}

impl CurlParamKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CurlParamKind::Applied => "applied",
            CurlParamKind::Ignored => "ignored",
            CurlParamKind::Rejected => "rejected",
            CurlParamKind::Unknown => "ignored",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeaderAction {
    Sent,
    Merged,
    Overridden,
    Ignored,
    Implicit,
    #[serde(other)]
    Unknown,
}

impl HeaderAction {
    pub fn as_str(self) -> &'static str {
        match self {
            HeaderAction::Sent => "sent",
            HeaderAction::Merged => "merged",
            HeaderAction::Overridden => "overridden",
            HeaderAction::Ignored => "ignored",
            HeaderAction::Implicit => "implicit",
            HeaderAction::Unknown => "ignored",
        }
    }
}

// ---------------------------------------------------------------------------
// 草稿模型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct KeyValueRow {
    pub id: String,
    pub name: String,
    pub value: String,
    pub enabled: bool,
    /// 导入时的原始 `name=value` / `name:value` / 片段文本；只有与当前 name/value 仍一致时才原样复用。
    pub raw: Option<String>,
    /// Cookie/表单/Query 行原始是否有等号；`None` = 默认按有等号处理。
    pub has_equals: Option<bool>,
    pub source: Option<String>,
}

impl Default for KeyValueRow {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            value: String::new(),
            enabled: true,
            raw: None,
            has_equals: None,
            source: None,
        }
    }
}

impl KeyValueRow {
    pub fn new(id: impl Into<String>, name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            value: value.into(),
            enabled: true,
            raw: None,
            has_equals: None,
            source: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AuthDraft {
    pub kind: AuthKind,
    pub token: String,
    pub username: String,
    pub password: String,
    pub custom_header_name: String,
    pub custom_header_value: String,
}

impl Default for AuthDraft {
    fn default() -> Self {
        Self {
            kind: AuthKind::None,
            token: String::new(),
            username: String::new(),
            password: String::new(),
            custom_header_name: String::new(),
            custom_header_value: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BodyDraft {
    pub kind: BodyKind,
    pub text: String,
    pub form: Vec<KeyValueRow>,
}

impl Default for BodyDraft {
    fn default() -> Self {
        Self {
            kind: BodyKind::None,
            text: String::new(),
            form: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OptionsDraft {
    /// `None` = 继承全局；`Some(true/false)` = 显式。
    pub timeout_ms: Option<i64>,
    pub proxy: String,
    pub proxy_authorization: String,
    pub follow_redirects: Option<bool>,
    pub insecure: Option<bool>,
}

impl Default for OptionsDraft {
    fn default() -> Self {
        Self {
            timeout_ms: None,
            proxy: String::new(),
            proxy_authorization: String::new(),
            follow_redirects: None,
            insecure: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DraftVariable {
    pub id: String,
    pub name: String,
    pub value: String,
    pub r#type: VariableType,
    pub enabled: bool,
}

impl Default for DraftVariable {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            value: String::new(),
            r#type: VariableType::String,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HttpDraft {
    pub schema_version: u32,
    pub source: DraftSource,
    /// 导入时的原始 cURL 原文；只在重新导入时替换，导出模板/实际 cURL 不修改它。
    pub raw_curl: Option<String>,
    pub editor_mode: EditorMode,
    pub method: String,
    /// 不含查询串的 URL 基址（可含协议、主机、路径、片段）；Query 行独立保存。
    pub url: String,
    pub query: Vec<KeyValueRow>,
    pub headers: Vec<KeyValueRow>,
    pub cookies: Vec<KeyValueRow>,
    pub auth: AuthDraft,
    pub body: BodyDraft,
    pub options: OptionsDraft,
    /// 请求级变量，优先级最高。
    pub variables: Vec<DraftVariable>,
    pub environment_id: Option<String>,
}

impl Default for HttpDraft {
    fn default() -> Self {
        Self {
            schema_version: 1,
            source: DraftSource::Manual,
            raw_curl: None,
            editor_mode: EditorMode::Params,
            method: "GET".to_string(),
            url: String::new(),
            query: Vec::new(),
            headers: Vec::new(),
            cookies: Vec::new(),
            auth: AuthDraft::default(),
            body: BodyDraft::default(),
            options: OptionsDraft::default(),
            variables: Vec::new(),
            environment_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConditionDraft {
    pub weekdays: Vec<i64>,
    pub time_start: String,
    pub time_end: String,
    pub require_ac: bool,
    pub require_network: bool,
    pub ip_pattern: String,
    pub day_type: String,
    pub expect_status: String,
    pub expr: String,
}

impl Default for ConditionDraft {
    fn default() -> Self {
        Self {
            weekdays: Vec::new(),
            time_start: String::new(),
            time_end: String::new(),
            require_ac: false,
            require_network: false,
            ip_pattern: String::new(),
            day_type: String::new(),
            expect_status: String::new(),
            expr: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RequestDraft {
    pub schema_version: u32,
    pub http: HttpDraft,
    pub precheck_enabled: bool,
    /// 前置请求：启用时可为 `None`（仅有本地/主机条件）。
    pub precheck: Option<HttpDraft>,
    pub conditions: ConditionDraft,
    pub expect_status: String,
    pub expect_body: String,
    pub expect_expr: String,
    pub notify_enabled: bool,
    /// 通知请求；启用时必须有值。`sendNotify` 永不持久化在草稿中。
    pub notify: Option<HttpDraft>,
}

impl Default for RequestDraft {
    fn default() -> Self {
        Self {
            schema_version: 1,
            http: default_http_draft(),
            precheck_enabled: false,
            precheck: None,
            conditions: ConditionDraft::default(),
            expect_status: String::new(),
            expect_body: String::new(),
            expect_expr: String::new(),
            notify_enabled: false,
            notify: None,
        }
    }
}

pub fn default_http_draft() -> HttpDraft {
    HttpDraft::default()
}

pub fn default_request_draft() -> RequestDraft {
    RequestDraft::default()
}

// ---------------------------------------------------------------------------
// 变量上下文与输出模型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VariableEntry {
    pub scope: VariableScope,
    pub scope_id: Option<String>,
    pub name: String,
    pub value: String,
    #[serde(rename = "type", alias = "valueType", alias = "value_type")]
    pub r#type: VariableType,
}

impl Default for VariableEntry {
    fn default() -> Self {
        Self {
            scope: VariableScope::Global,
            scope_id: None,
            name: String::new(),
            value: String::new(),
            r#type: VariableType::String,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VariableSnapshot {
    pub environment_id: Option<String>,
    pub environment_name: Option<String>,
    /// 只含历史上实际解析过且仍存在的变量（含请求覆盖）；不复制无关环境凭据。
    pub entries: Vec<VariableEntry>,
    pub taken_at: i64,
}

impl Default for VariableSnapshot {
    fn default() -> Self {
        Self {
            environment_id: None,
            environment_name: None,
            entries: Vec::new(),
            taken_at: 0,
        }
    }
}

/// 变量上下文。`snapshot` 为 `Some` 时完全用 `snapshot.entries` 解析（历史按当时值回放）。
///
/// serde 同时接受 camelCase 与 snake_case 字段名（API 侧两种写法都能传入）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VariableContext {
    #[serde(alias = "global")]
    pub global: Vec<VariableEntry>,
    #[serde(alias = "environment")]
    pub environment: Vec<VariableEntry>,
    #[serde(alias = "request")]
    pub request: Vec<VariableEntry>,
    #[serde(alias = "environment_id")]
    pub environment_id: Option<String>,
    #[serde(alias = "environment_name")]
    pub environment_name: Option<String>,
    pub snapshot: Option<VariableSnapshot>,
}

impl VariableContext {
    /// 用全局/环境变量构造 current 模式的上下文。
    pub fn current(
        global: Vec<VariableEntry>,
        environment: Vec<VariableEntry>,
        environment_id: Option<String>,
        environment_name: Option<String>,
    ) -> Self {
        Self {
            global,
            environment,
            request: Vec::new(),
            environment_id,
            environment_name,
            snapshot: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FieldIssue {
    pub code: String,
    pub field: String,
    pub message: String,
    pub hint: Option<String>,
    pub row_id: Option<String>,
}

impl Default for FieldIssue {
    fn default() -> Self {
        Self {
            code: String::new(),
            field: String::new(),
            message: String::new(),
            hint: None,
            row_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CurlParamInfo {
    pub flag: String,
    pub kind: CurlParamKind,
    pub detail: String,
}

impl Default for CurlParamInfo {
    fn default() -> Self {
        Self {
            flag: String::new(),
            kind: CurlParamKind::Unknown,
            detail: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HeaderPlanRow {
    pub row_id: Option<String>,
    pub name: String,
    pub value: String,
    pub action: HeaderAction,
    pub reason: String,
}

impl Default for HeaderPlanRow {
    fn default() -> Self {
        Self {
            row_id: None,
            name: String::new(),
            value: String::new(),
            action: HeaderAction::Ignored,
            reason: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderPair {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ResolvedOptions {
    pub insecure: Option<bool>,
    pub redirect: Option<RedirectMode>,
    pub timeout_ms: Option<i64>,
    pub proxy: Option<String>,
    pub proxy_authorization: Option<String>,
}

impl Default for ResolvedOptions {
    fn default() -> Self {
        Self {
            insecure: None,
            redirect: None,
            timeout_ms: None,
            proxy: None,
            proxy_authorization: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ResolvedRequest {
    pub method: String,
    pub url: String,
    /// 最终生效且已按旧执行器规则合并后的头。
    pub headers: Vec<HeaderPair>,
    pub body: Option<String>,
    pub options: ResolvedOptions,
    pub header_plan: Vec<HeaderPlanRow>,
    /// 应用侧最终配置（已展开变量）的 Bash cURL；不可无损表达项写入 warnings。
    pub actual_curl: String,
    /// 保留变量占位符的模板 cURL（只含启用项）。
    pub template_curl: String,
}

impl Default for ResolvedRequest {
    fn default() -> Self {
        Self {
            method: "GET".to_string(),
            url: String::new(),
            headers: Vec::new(),
            body: None,
            options: ResolvedOptions::default(),
            header_plan: Vec::new(),
            actual_curl: String::new(),
            template_curl: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PreviewResponse {
    pub ok: bool,
    pub main: Option<ResolvedRequest>,
    pub precheck: Option<ResolvedRequest>,
    pub notify: Option<ResolvedRequest>,
    /// 实际参与本次解析的变量及其来源。
    pub variables: Vec<VariableEntry>,
    pub warnings: Vec<FieldIssue>,
    pub errors: Vec<FieldIssue>,
    /// 本次解析使用的变量快照（current 模式也返回，发送/保存历史时可直接存）。
    pub variable_snapshot: VariableSnapshot,
}

impl Default for PreviewResponse {
    fn default() -> Self {
        Self {
            ok: false,
            main: None,
            precheck: None,
            notify: None,
            variables: Vec::new(),
            warnings: Vec::new(),
            errors: Vec::new(),
            variable_snapshot: VariableSnapshot::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ParseDraftResult {
    pub draft: RequestDraft,
    pub params: Vec<CurlParamInfo>,
    pub warnings: Vec<FieldIssue>,
    pub errors: Vec<FieldIssue>,
}

impl Default for ParseDraftResult {
    fn default() -> Self {
        Self {
            draft: default_request_draft(),
            params: Vec::new(),
            warnings: Vec::new(),
            errors: Vec::new(),
        }
    }
}

/// 草稿固定为可执行任务字段后的结果（供 API / 前端创建任务；不含调度、名称等）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TaskDraftFields {
    pub main: ResolvedRequest,
    pub precheck: Option<ResolvedRequest>,
    pub notify: Option<ResolvedRequest>,
    pub precheck_enabled: bool,
    pub notify_enabled: bool,
    pub conditions: ConditionDraft,
    pub expect_status: String,
    pub expect_body: String,
    pub expect_expr: String,
}

impl Default for TaskDraftFields {
    fn default() -> Self {
        Self {
            main: ResolvedRequest::default(),
            precheck: None,
            notify: None,
            precheck_enabled: false,
            notify_enabled: false,
            conditions: ConditionDraft::default(),
            expect_status: String::new(),
            expect_body: String::new(),
            expect_expr: String::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// 基础工具
// ---------------------------------------------------------------------------

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn issue(
    code: &str,
    field: impl Into<String>,
    message: impl Into<String>,
    hint: Option<String>,
    row_id: Option<&str>,
) -> FieldIssue {
    FieldIssue {
        code: code.to_string(),
        field: field.into(),
        message: message.into(),
        hint,
        row_id: row_id.map(str::to_string),
    }
}

fn row_id(row: &KeyValueRow) -> Option<String> {
    if row.id.is_empty() {
        None
    } else {
        Some(row.id.clone())
    }
}

fn placeholder_text(name: &str) -> String {
    format!("{{{{{name}}}}}")
}

fn dedupe_issues(issues: &mut Vec<FieldIssue>) {
    let mut seen: HashSet<(String, String, Option<String>, String)> = HashSet::new();
    issues.retain(|item| {
        seen.insert((
            item.code.clone(),
            item.field.clone(),
            item.row_id.clone(),
            item.message.clone(),
        ))
    });
}

// ---------------------------------------------------------------------------
// 模型归一化 / 变量值校验
// ---------------------------------------------------------------------------

/// 宽容地把 JSON 值归一化为 `RequestDraft`：缺字段补默认值，多余字段忽略；也接受 JSON 字符串。
pub fn normalize_draft_json(value: &Json) -> Result<RequestDraft, String> {
    let owned: Json = match value {
        Json::String(text) => {
            serde_json::from_str::<Json>(text).map_err(|error| format!("草稿 JSON 无效: {error}"))?
        }
        other => other.clone(),
    };
    let mut draft: RequestDraft =
        serde_json::from_value(owned).map_err(|error| format!("草稿 JSON 无效: {error}"))?;
    draft.schema_version = 1;
    draft.http.schema_version = 1;
    if draft.http.method.trim().is_empty() {
        draft.http.method = "GET".to_string();
    }
    Ok(draft)
}

/// 校验变量类型：string 任意；number 需 f64 可解析且有限；boolean 仅 true/false；json 需可解析。
pub fn variable_value_valid(name: &str, value: &str, kind: &str) -> Result<(), String> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err("变量名不能为空".to_string());
    }
    match kind.trim().to_ascii_lowercase().as_str() {
        "string" | "" => Ok(()),
        "number" => {
            let text = value.trim();
            if text.is_empty() {
                return Err(format!("变量 {trimmed_name} 类型为 number，但值为空"));
            }
            match text.parse::<f64>() {
                Ok(number) if number.is_finite() => Ok(()),
                _ => Err(format!(
                    "变量 {trimmed_name} 类型为 number，但值不是有效数字: {value}"
                )),
            }
        }
        "boolean" => {
            let text = value.trim();
            if text == "true" || text == "false" {
                Ok(())
            } else {
                Err(format!(
                    "变量 {trimmed_name} 类型为 boolean，但值只能是 true 或 false: {value}"
                ))
            }
        }
        "json" => serde_json::from_str::<Json>(value).map(|_| ()).map_err(|error| {
            format!("变量 {trimmed_name} 类型为 json，但值不是有效 JSON: {error}")
        }),
        other => Err(format!(
            "未知变量类型: {other}（仅支持 string/number/boolean/json）"
        )),
    }
}

fn scope_rank(scope: VariableScope) -> u8 {
    match scope {
        VariableScope::Request => 3,
        VariableScope::Environment => 2,
        VariableScope::Global => 1,
        VariableScope::Unknown => 0,
    }
}

/// 合并当前生效变量：snapshot 模式只用 snapshot.entries；否则 request > environment > global。
/// 返回顺序：request、environment、global（各自保持出现顺序）。
fn build_effective_variables(
    draft: &RequestDraft,
    context: &VariableContext,
) -> (Vec<VariableEntry>, Vec<FieldIssue>) {
    let mut errors: Vec<FieldIssue> = Vec::new();
    let mut selected: HashMap<String, VariableEntry> = HashMap::new();
    // 按作用域分桶记录出现顺序：request / environment / global / unknown。
    let mut orders: [Vec<String>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    macro_rules! insert_entry {
        ($entry:expr) => {{
            let entry = $entry;
            let rank = scope_rank(entry.scope) as usize;
            if !orders[rank].contains(&entry.name) {
                orders[rank].push(entry.name.clone());
            }
            selected.insert(entry.name.clone(), entry);
        }};
    }

    if let Some(snapshot) = &context.snapshot {
        let mut seen: HashSet<(u8, String)> = HashSet::new();
        for raw in &snapshot.entries {
            let mut entry = raw.clone();
            entry.name = entry.name.trim().to_string();
            if entry.name.is_empty() {
                continue;
            }
            if entry.scope == VariableScope::Environment && entry.scope_id.is_none() {
                entry.scope_id = snapshot.environment_id.clone();
            }
            let rank = scope_rank(entry.scope);
            if !seen.insert((rank, entry.name.clone())) {
                errors.push(issue(
                    "VARIABLE_DUPLICATE",
                    "variables",
                    format!("变量名重复: {}（同一作用域内名称必须唯一）", entry.name),
                    None,
                    None,
                ));
            }
            let replace = match selected.get(&entry.name) {
                Some(existing) => rank >= scope_rank(existing.scope),
                None => true,
            };
            if replace {
                insert_entry!(entry);
            }
        }
    } else {
        let mut global_seen: HashSet<String> = HashSet::new();
        for raw in &context.global {
            let mut entry = raw.clone();
            entry.scope = VariableScope::Global;
            entry.scope_id = None;
            entry.name = entry.name.trim().to_string();
            if entry.name.is_empty() {
                continue;
            }
            if !global_seen.insert(entry.name.clone()) {
                errors.push(issue(
                    "VARIABLE_DUPLICATE",
                    "variables",
                    format!("全局变量名重复: {}", entry.name),
                    None,
                    None,
                ));
            }
            insert_entry!(entry);
        }

        let mut env_seen: HashSet<String> = HashSet::new();
        for raw in &context.environment {
            let mut entry = raw.clone();
            entry.scope = VariableScope::Environment;
            if entry.scope_id.is_none() {
                entry.scope_id = context.environment_id.clone();
            }
            entry.name = entry.name.trim().to_string();
            if entry.name.is_empty() {
                continue;
            }
            if !env_seen.insert(entry.name.clone()) {
                errors.push(issue(
                    "VARIABLE_DUPLICATE",
                    "variables",
                    format!("环境变量名重复: {}", entry.name),
                    None,
                    None,
                ));
            }
            insert_entry!(entry);
        }

        let mut request_seen: HashSet<String> = HashSet::new();
        for raw in &context.request {
            let mut entry = raw.clone();
            entry.scope = VariableScope::Request;
            entry.scope_id = None;
            entry.name = entry.name.trim().to_string();
            if entry.name.is_empty() {
                continue;
            }
            if !request_seen.insert(entry.name.clone()) {
                errors.push(issue(
                    "VARIABLE_DUPLICATE",
                    "variables",
                    format!("请求级变量名重复: {}", entry.name),
                    None,
                    None,
                ));
            }
            insert_entry!(entry);
        }
        // 注意：API 可能把草稿的请求级变量同时放进 context.request（同一来源的两种传法），
        // 所以 context.request 与 draft.http.variables 之间同名不算重名；草稿中的值优先。
        // 只有 context.request 内部、或 draft.http.variables 内部重复才是错误。
        let mut draft_request_seen: HashSet<String> = HashSet::new();
        for (index, variable) in draft.http.variables.iter().enumerate() {
            if !variable.enabled {
                continue;
            }
            let name = variable.name.trim().to_string();
            if name.is_empty() {
                errors.push(issue(
                    "VARIABLE_INVALID_NAME",
                    format!("http.variables[{index}].name"),
                    "请求级变量名不能为空",
                    None,
                    None,
                ));
                continue;
            }
            if !draft_request_seen.insert(name.clone()) {
                errors.push(issue(
                    "VARIABLE_DUPLICATE",
                    format!("http.variables[{index}].name"),
                    format!("请求级变量名重复: {name}（同一作用域内名称必须唯一）"),
                    None,
                    None,
                ));
            }
            insert_entry!(VariableEntry {
                scope: VariableScope::Request,
                scope_id: None,
                name,
                value: variable.value.clone(),
                r#type: variable.r#type,
            });
        }
    }

    let mut entries: Vec<VariableEntry> = Vec::new();
    for rank in [3usize, 2, 1, 0] {
        for name in &orders[rank] {
            if let Some(entry) = selected.get(name) {
                if scope_rank(entry.scope) as usize == rank {
                    entries.push(entry.clone());
                }
            }
        }
    }
    (entries, errors)
}

/// 返回当前生效变量全集（request > environment > global；snapshot 模式只用 snapshot.entries）
/// 以及变量定义层面的错误（重名、请求级变量名为空）。预览时 `variables` 只返回实际被引用的子集。
pub fn resolve_variables(
    draft: &RequestDraft,
    context: &VariableContext,
) -> (Vec<VariableEntry>, Vec<FieldIssue>) {
    build_effective_variables(draft, context)
}

// ---------------------------------------------------------------------------
// 模板扫描与变量展开
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum TmplSeg {
    Literal(String),
    EscapedOpen,
    Placeholder(String),
}

fn split_segments(template: &str) -> Result<Vec<TmplSeg>, usize> {
    let mut segments: Vec<TmplSeg> = Vec::new();
    let mut literal = String::new();
    let mut index = 0usize;
    while index < template.len() {
        let rest = &template[index..];
        if rest.starts_with("\\{{") {
            if !literal.is_empty() {
                segments.push(TmplSeg::Literal(std::mem::take(&mut literal)));
            }
            segments.push(TmplSeg::EscapedOpen);
            index += 3;
            continue;
        }
        if rest.starts_with("{{") {
            if let Some(offset) = rest[2..].find("}}") {
                if !literal.is_empty() {
                    segments.push(TmplSeg::Literal(std::mem::take(&mut literal)));
                }
                let name = rest[2..2 + offset].trim().to_string();
                segments.push(TmplSeg::Placeholder(name));
                index += 2 + offset + 2;
                continue;
            }
            return Err(index);
        }
        let ch = rest.chars().next().unwrap_or('\0');
        literal.push(ch);
        index += ch.len_utf8();
    }
    if !literal.is_empty() {
        segments.push(TmplSeg::Literal(literal));
    }
    Ok(segments)
}

fn push_unclosed(field: &str, position: usize, row: Option<&str>, errors: &mut Vec<FieldIssue>) {
    errors.push(issue(
        "VARIABLE_UNCLOSED",
        field,
        format!("变量占位符缺少 }}（位置 {position}）"),
        Some("字面量 {{ 请写成 \\{{".to_string()),
        row,
    ));
}

fn segments_or_err(
    template: &str,
    field: &str,
    row: Option<&str>,
    errors: &mut Vec<FieldIssue>,
) -> Option<Vec<TmplSeg>> {
    match split_segments(template) {
        Ok(segments) => Some(segments),
        Err(position) => {
            push_unclosed(field, position, row, errors);
            None
        }
    }
}

#[derive(Debug, Clone)]
struct ResolvedVar {
    text: String,
    value_type: VariableType,
    valid: bool,
}

/// 单次预览允许的变量展开输出上限（字节）。深度上限只能挡住无限递归，挡不住
/// 「每层引用下一层多次」的指数 fan-out，所以还要按实际展开/插入的字节数封顶。
const MAX_EXPANDED_BYTES: usize = 4 * 1024 * 1024;

/// 变量展开器：按名称取值、展开嵌套引用、检测循环/深度/类型错误并记录实际用到的变量。
struct Expander {
    map: HashMap<String, VariableEntry>,
    used_order: Vec<String>,
    used_set: HashSet<String>,
    stack: Vec<String>,
    expanded_bytes: usize,
    budget_exceeded: bool,
}

impl Expander {
    fn new(entries: &[VariableEntry]) -> Self {
        let mut map = HashMap::new();
        for entry in entries {
            map.insert(entry.name.clone(), entry.clone());
        }
        Self {
            map,
            used_order: Vec::new(),
            used_set: HashSet::new(),
            stack: Vec::new(),
            expanded_bytes: 0,
            budget_exceeded: false,
        }
    }

    /// 只检查不再提交；用于编码/转义前先按原始长度挡掉超大变量值。
    fn can_spend(&self, amount: usize) -> bool {
        !self.budget_exceeded
            && self
                .expanded_bytes
                .saturating_add(amount)
                <= MAX_EXPANDED_BYTES
    }

    /// 提交实际写入输出的字节数；首次越界时记录一次 `VARIABLE_TOO_LARGE` 并永久停止展开。
    fn spend(
        &mut self,
        amount: usize,
        field: &str,
        row: Option<&str>,
        errors: &mut Vec<FieldIssue>,
    ) -> bool {
        if self.budget_exceeded {
            return false;
        }
        if !self.can_spend(amount) {
            self.budget_exceeded = true;
            errors.push(issue(
                "VARIABLE_TOO_LARGE",
                field,
                format!(
                    "变量展开结果超过 {} 字节上限，已停止展开",
                    MAX_EXPANDED_BYTES
                ),
                Some("请精简变量值或减少对同一变量的重复引用".to_string()),
                row,
            ));
            return false;
        }
        self.expanded_bytes += amount;
        true
    }

    fn used_entries(&self) -> Vec<VariableEntry> {
        self.used_order
            .iter()
            .filter_map(|name| self.map.get(name).cloned())
            .collect()
    }

    fn resolve_named(
        &mut self,
        raw_name: &str,
        field: &str,
        row: Option<&str>,
        errors: &mut Vec<FieldIssue>,
    ) -> Option<ResolvedVar> {
        if self.budget_exceeded {
            return None;
        }
        let name = raw_name.trim();
        if name.is_empty() {
            errors.push(issue(
                "VARIABLE_INVALID_NAME",
                field,
                "变量名不能为空",
                Some("占位符应写作 {{name}}".to_string()),
                row,
            ));
            return None;
        }
        if let Some(position) = self.stack.iter().position(|item| item == name) {
            let mut chain = self.stack[position..].to_vec();
            chain.push(name.to_string());
            errors.push(issue(
                "VARIABLE_CYCLE",
                field,
                format!("变量循环引用: {}", chain.join(" → ")),
                Some("请修改变量值以打破循环引用".to_string()),
                row,
            ));
            return None;
        }
        let entry = match self.map.get(name) {
            Some(entry) => entry.clone(),
            None => {
                errors.push(issue(
                    "VARIABLE_MISSING",
                    field,
                    format!("未找到变量 {}", placeholder_text(name)),
                    Some(format!("请在全局、当前环境或请求变量中定义 {name}")),
                    row,
                ));
                return None;
            }
        };
        if !self.used_set.contains(name) {
            self.used_set.insert(name.to_string());
            self.used_order.push(name.to_string());
        }
        if self.stack.len() >= 20 {
            errors.push(issue(
                "VARIABLE_DEPTH",
                field,
                format!("变量引用超过 20 层（{}）", placeholder_text(name)),
                Some("请简化变量之间的嵌套引用".to_string()),
                row,
            ));
            return None;
        }
        self.stack.push(name.to_string());
        let expanded = render_plain_actual(&entry.value, self, field, row, errors);
        self.stack.pop();
        if self.budget_exceeded {
            // 展开预算已耗尽：不再做类型校验/继续向内层展开，交给调用方中止渲染。
            return None;
        }
        let mut valid = true;
        if let Err(message) = variable_value_valid(&entry.name, &expanded, entry.r#type.as_str()) {
            errors.push(issue(
                "VARIABLE_TYPE",
                field,
                message,
                Some(format!(
                    "变量 {} 声明为 {}，但展开后的值不合法；请修改变量值或类型",
                    placeholder_text(&entry.name),
                    entry.r#type.as_str()
                )),
                row,
            ));
            valid = false;
        }
        Some(ResolvedVar {
            text: expanded,
            value_type: entry.r#type,
            valid,
        })
    }
}

/// 纯文本替换（Header、Raw Body、变量值内部、表单名）：值不编码，`\{{` → `{{`。
fn render_plain_actual(
    template: &str,
    expander: &mut Expander,
    field: &str,
    row: Option<&str>,
    errors: &mut Vec<FieldIssue>,
) -> String {
    let Some(segments) = segments_or_err(template, field, row, errors) else {
        return template.to_string();
    };
    let mut out = String::new();
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => out.push_str(&text),
            TmplSeg::EscapedOpen => out.push_str("{{"),
            TmplSeg::Placeholder(name) => match expander.resolve_named(&name, field, row, errors) {
                Some(value) => {
                    if !expander.spend(value.text.len(), field, row, errors) {
                        break;
                    }
                    out.push_str(&value.text);
                }
                None => {
                    if expander.budget_exceeded {
                        break;
                    }
                    out.push_str(&placeholder_text(&name));
                }
            },
        }
    }
    out
}

/// 导出模板用纯文本：占位符保留为 `{{name}}`，字面 `{{`（来自 `\{{`）重新转义为 `\{{`。
fn render_plain_template_export(template: &str) -> String {
    let Ok(segments) = split_segments(template) else {
        return template.to_string();
    };
    let mut out = String::new();
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => out.push_str(&text),
            TmplSeg::EscapedOpen => out.push_str("\\{{"),
            TmplSeg::Placeholder(name) => out.push_str(&placeholder_text(&name)),
        }
    }
    out
}

/// 按 `encodeURIComponent` 规则编码一次（URL 路径/Query/表单/Cookie 替换值）。
fn render_encoded_actual(
    template: &str,
    expander: &mut Expander,
    field: &str,
    row: Option<&str>,
    errors: &mut Vec<FieldIssue>,
) -> String {
    let Some(segments) = segments_or_err(template, field, row, errors) else {
        return encode_uri_component(template);
    };
    let mut out = String::new();
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => out.push_str(&encode_uri_component(&text)),
            TmplSeg::EscapedOpen => out.push_str(&encode_uri_component("{{")),
            TmplSeg::Placeholder(name) => match expander.resolve_named(&name, field, row, errors) {
                Some(value) => {
                    // 编码最多放大到 3 倍；先按原始长度挡掉明显超限的值，再按实际写入量计费。
                    if !expander.can_spend(value.text.len()) {
                        expander.spend(value.text.len(), field, row, errors);
                        break;
                    }
                    let encoded = encode_uri_component(&value.text);
                    if !expander.spend(encoded.len(), field, row, errors) {
                        break;
                    }
                    out.push_str(&encoded);
                }
                None => {
                    if expander.budget_exceeded {
                        break;
                    }
                    out.push_str(&placeholder_text(&name));
                }
            },
        }
    }
    out
}

/// 导出模板用编码文本：字面量编码，占位符保留为可见的 `{{name}}`。
fn render_encoded_template_export(template: &str) -> String {
    let Ok(segments) = split_segments(template) else {
        return encode_uri_component(template);
    };
    let mut out = String::new();
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => out.push_str(&encode_uri_component(&text)),
            TmplSeg::EscapedOpen => out.push_str(&encode_uri_component("{{")),
            TmplSeg::Placeholder(name) => out.push_str(&placeholder_text(&name)),
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawFragmentContext {
    Query,
    Cookie,
}

/// 原始 Query/Cookie 片段（已含原始编码）的变量替换：字面量原样保留，只对变量替换值编码一次。
fn render_raw_fragment_actual(
    template: &str,
    context: RawFragmentContext,
    expander: &mut Expander,
    field: &str,
    row: Option<&str>,
    errors: &mut Vec<FieldIssue>,
) -> String {
    let _ = context;
    let Some(segments) = segments_or_err(template, field, row, errors) else {
        return template.to_string();
    };
    let mut out = String::new();
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => out.push_str(&text),
            TmplSeg::EscapedOpen => out.push_str("{{"),
            TmplSeg::Placeholder(name) => match expander.resolve_named(&name, field, row, errors) {
                Some(value) => {
                    if !expander.can_spend(value.text.len()) {
                        expander.spend(value.text.len(), field, row, errors);
                        break;
                    }
                    let encoded = encode_uri_component(&value.text);
                    if !expander.spend(encoded.len(), field, row, errors) {
                        break;
                    }
                    out.push_str(&encoded);
                }
                None => {
                    if expander.budget_exceeded {
                        break;
                    }
                    out.push_str(&placeholder_text(&name));
                }
            },
        }
    }
    out
}

/// 原始片段导出为模板：占位符保留；字面转义在 URL/Query 中写成 `%7B%7B`（避免二次解析），Cookie 保留 `\{{`。
fn render_raw_fragment_template(template: &str, context: RawFragmentContext) -> String {
    let Ok(segments) = split_segments(template) else {
        return template.to_string();
    };
    let mut out = String::new();
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => out.push_str(&text),
            TmplSeg::EscapedOpen => match context {
                RawFragmentContext::Query => out.push_str("%7B%7B"),
                RawFragmentContext::Cookie => out.push_str("\\{{"),
            },
            TmplSeg::Placeholder(name) => out.push_str(&placeholder_text(&name)),
        }
    }
    out
}

fn json_escape_string_content(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}

fn json_quote(value: &str) -> String {
    format!("\"{}\"", json_escape_string_content(value))
}

/// 含 `{{占位符}}` 的正文是否具有合法 JSON 模板结构：字符串外的占位符可写入任意类型化
/// JSON 值（掩码为 `null`），字符串内的占位符是转义后的字符串内容（掩码为空）。
/// 仅对象/数组形态算 JSON 模板，避免把单独的 `{{x}}` 原始正文误判成 JSON。
/// 用于 cURL 再导入：即使 Content-Type 是 text/plain 或对应行被禁用，也不丢 JSON 类型。
fn json_template_looks_valid(template: &str) -> bool {
    if !template.contains("{{") {
        return false;
    }
    let trimmed = template.trim_start();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return false;
    }
    let Ok(segments) = split_segments(template) else {
        return false;
    };
    let mut masked = String::with_capacity(template.len());
    let mut in_string = false;
    let mut escaped = false;
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => {
                for ch in text.chars() {
                    masked.push(ch);
                    if in_string {
                        if escaped {
                            escaped = false;
                        } else if ch == '\\' {
                            escaped = true;
                        } else if ch == '"' {
                            in_string = false;
                        }
                    } else if ch == '"' {
                        in_string = true;
                        escaped = false;
                    }
                }
            }
            TmplSeg::EscapedOpen => masked.push_str("{{"),
            TmplSeg::Placeholder(_) => {
                if !in_string {
                    masked.push_str("null");
                }
            }
        }
    }
    serde_json::from_str::<Json>(&masked).is_ok()
}

/// number 变量按解析后的 f64 规范序列化为合法 JSON 数字：`01`→`1`、`+1`→`1`、
/// `1.`→`1`、`.5`→`0.5`。f64 不可解析/非有限时返回 None（由上层回退原文并已有类型错误）。
fn canonical_json_number(text: &str) -> Option<String> {
    let trimmed = text.trim();
    // 原文已经是合法 JSON 数字（含整数、小数、指数）时原样保留，避免 `42` 变成 `42.0`、
    // `1e3` 变成 `1000.0` 这类精度/形态漂移。
    if let Ok(value) = serde_json::from_str::<Json>(trimmed) {
        if value.is_number() {
            return Some(trimmed.to_string());
        }
    }
    // 否则（f64 可解析但非 JSON 数字语法：`01`、`+1`、`1.`、`.5` 等）按解析值规范化。
    let number = trimmed.parse::<f64>().ok()?;
    if !number.is_finite() {
        return None;
    }
    if number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_992.0 {
        return Some(format!("{}", number as i64));
    }
    serde_json::Number::from_f64(number).map(|value| value.to_string())
}

/// JSON Body 的变量替换：字符串内按 JSON 字符串转义；字符串外按变量显式类型写入原始 JSON。
/// 返回 (渲染后的正文, 是否解析过占位符)。
fn render_json_body_actual(
    template: &str,
    expander: &mut Expander,
    field: &str,
    row: Option<&str>,
    errors: &mut Vec<FieldIssue>,
) -> (String, bool) {
    let Some(segments) = segments_or_err(template, field, row, errors) else {
        return (template.to_string(), template.contains("{{"));
    };
    let mut out = String::new();
    let mut in_string = false;
    let mut escaped = false;

    let push_literal = |text: &str, out: &mut String, in_string: &mut bool, escaped: &mut bool| {
        for ch in text.chars() {
            out.push(ch);
            if *in_string {
                if *escaped {
                    *escaped = false;
                } else if ch == '\\' {
                    *escaped = true;
                } else if ch == '"' {
                    *in_string = false;
                }
            } else if ch == '"' {
                *in_string = true;
                *escaped = false;
            }
        }
    };

    let mut had_placeholder = false;
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => push_literal(&text, &mut out, &mut in_string, &mut escaped),
            TmplSeg::EscapedOpen => {
                out.push_str("{{");
            }
            TmplSeg::Placeholder(name) => {
                had_placeholder = true;
                let resolved = expander.resolve_named(&name, field, row, errors);
                match resolved {
                    Some(value) => {
                        if in_string {
                            // 转义最多放大数倍；先按原始长度挡掉超大值，再按实际写入量计费。
                            if !expander.can_spend(value.text.len()) {
                                expander.spend(value.text.len(), field, row, errors);
                                break;
                            }
                            let escaped_text = json_escape_string_content(&value.text);
                            if !expander.spend(escaped_text.len(), field, row, errors) {
                                break;
                            }
                            out.push_str(&escaped_text);
                        } else {
                            let rendered = match value.value_type {
                                VariableType::String | VariableType::Unknown => {
                                    json_quote(&value.text)
                                }
                                VariableType::Number => canonical_json_number(&value.text)
                                    .unwrap_or_else(|| value.text.trim().to_string()),
                                VariableType::Boolean | VariableType::Json => {
                                    if value.valid {
                                        value.text.trim().to_string()
                                    } else {
                                        // 类型错误已记录；保留原文以便定位。
                                        value.text.trim().to_string()
                                    }
                                }
                            };
                            if !expander.can_spend(value.text.len()) {
                                expander.spend(value.text.len(), field, row, errors);
                                break;
                            }
                            if !expander.spend(rendered.len(), field, row, errors) {
                                break;
                            }
                            out.push_str(&rendered);
                        }
                    }
                    None => {
                        if expander.budget_exceeded {
                            break;
                        }
                        out.push_str(&placeholder_text(&name));
                    }
                }
            }
        }
    }
    (out, had_placeholder)
}

// ---------------------------------------------------------------------------
// URL / Query / Cookie / Form 片段
// ---------------------------------------------------------------------------

const FULL_URL_SCHEMES: [&str; 2] = ["http://", "https://"];

fn is_full_url_value(value: &str) -> bool {
    let lower = value.trim_start().to_ascii_lowercase();
    FULL_URL_SCHEMES.iter().any(|prefix| lower.starts_with(prefix))
}

/// 模板里 authority 区段（`scheme://` 之后到第一个 `/`、`?`、`#` 之前）的字节范围。
fn url_authority_range(template: &str) -> Option<(usize, usize)> {
    let scheme_sep = template.find("://")?;
    let start = scheme_sep + 3;
    let rest = &template[start..];
    let len = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some((start, start + len))
}

/// authority 内（host[:port]、IPv6、userinfo）的替换值：仍按 encodeURIComponent 编码，
/// 但保留 `:`、`[`、`]`，使 `{{host}}=127.0.0.1:18081`、`[{{host}}]=[::1]` 可用；
/// 空格、`/`、`@`、`?`、`#` 仍会被编码，不能借主机变量注入路径、userinfo 或查询串。
fn encode_authority_value(value: &str) -> String {
    encode_uri_component(value)
        .replace("%3A", ":")
        .replace("%5B", "[")
        .replace("%5D", "]")
}

fn render_url_path_actual(
    template: &str,
    expander: &mut Expander,
    field: &str,
    row: Option<&str>,
    errors: &mut Vec<FieldIssue>,
) -> String {
    let Some(segments) = segments_or_err(template, field, row, errors) else {
        return template.to_string();
    };
    let authority = url_authority_range(template);
    let mut out = String::new();
    let mut at_start = true;
    let mut cursor = 0usize;
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => {
                out.push_str(&text);
                cursor += text.len();
                at_start = false;
            }
            TmplSeg::EscapedOpen => {
                out.push_str("{{");
                cursor += 3;
                at_start = false;
            }
            TmplSeg::Placeholder(name) => {
                let allow_full_url = at_start;
                at_start = false;
                let placeholder_start = cursor;
                let raw_len = template[placeholder_start + 2..]
                    .find("}}")
                    .unwrap_or(name.len());
                cursor = placeholder_start + 2 + raw_len + 2;
                let in_authority = matches!(
                    authority,
                    Some((start, end)) if placeholder_start >= start && placeholder_start < end
                );
                match expander.resolve_named(&name, field, row, errors) {
                    Some(value) => {
                        if !expander.can_spend(value.text.len()) {
                            expander.spend(value.text.len(), field, row, errors);
                            break;
                        }
                        let rendered = if allow_full_url && is_full_url_value(&value.text) {
                            value.text.clone()
                        } else if in_authority {
                            encode_authority_value(&value.text)
                        } else {
                            encode_uri_component(&value.text)
                        };
                        if !expander.spend(rendered.len(), field, row, errors) {
                            break;
                        }
                        out.push_str(&rendered);
                    }
                    None => {
                        if expander.budget_exceeded {
                            break;
                        }
                        out.push_str(&placeholder_text(&name));
                    }
                }
            }
        }
    }
    out
}

fn render_url_path_template_export(template: &str) -> String {
    let Ok(segments) = split_segments(template) else {
        return template.to_string();
    };
    let mut out = String::new();
    for segment in segments {
        match segment {
            TmplSeg::Literal(text) => out.push_str(&text),
            TmplSeg::EscapedOpen => out.push_str("%7B%7B"),
            TmplSeg::Placeholder(name) => out.push_str(&placeholder_text(&name)),
        }
    }
    out
}

/// 与 `curl_parser::append_query` 相同的拼接规则；额外支持基址里带 `?`（空查询被保留）。
fn compose_url(base: &str, query: &str) -> String {
    if query.is_empty() {
        return base.to_string();
    }
    let hash = base.find('#');
    let (before, fragment) = match hash {
        Some(index) => (&base[..index], &base[index..]),
        None => (base, ""),
    };
    let separator = if before.contains('?') {
        if before.ends_with('?') || before.ends_with('&') {
            ""
        } else {
            "&"
        }
    } else {
        "?"
    };
    format!("{before}{separator}{query}{fragment}")
}

fn decode_query_component(value: &str) -> String {
    let with_spaces = value.replace('+', " ");
    percent_decode_str(&with_spaces).decode_utf8_lossy().to_string()
}

fn query_row_from_fragment(fragment: &str, source: &str, id: String) -> KeyValueRow {
    if fragment.is_empty() {
        return KeyValueRow {
            id,
            name: String::new(),
            value: String::new(),
            enabled: true,
            raw: Some(String::new()),
            has_equals: None,
            source: Some(source.to_string()),
        };
    }
    let (name, value, has_equals) = match fragment.find('=') {
        Some(index) => (
            decode_query_component(&fragment[..index]),
            decode_query_component(&fragment[index + 1..]),
            true,
        ),
        None => (decode_query_component(fragment), String::new(), false),
    };
    KeyValueRow {
        id,
        name,
        value,
        enabled: true,
        raw: Some(fragment.to_string()),
        has_equals: Some(has_equals),
        source: Some(source.to_string()),
    }
}

/// 把原始 URL 拆成「不含查询串的基址 + Query 行」；保留空查询 `?` 与片段位置。
fn split_url_query(raw_url: &str) -> (String, Vec<KeyValueRow>, usize) {
    let hash_index = raw_url.find('#');
    let query_search_end = hash_index.unwrap_or(raw_url.len());
    let Some(question) = raw_url[..query_search_end].find('?') else {
        return (raw_url.to_string(), Vec::new(), 0);
    };
    let fragment = hash_index.map(|index| &raw_url[index..]).unwrap_or("");
    let query_text = &raw_url[question + 1..query_search_end];
    let base = if query_text.is_empty() {
        format!("{}{}{}", &raw_url[..question], "?", fragment)
    } else {
        format!("{}{}", &raw_url[..question], fragment)
    };
    let mut rows: Vec<KeyValueRow> = Vec::new();
    let mut next = 1usize;
    if !query_text.is_empty() {
        for fragment_text in query_text.split('&') {
            let id = format!("q{next}");
            next += 1;
            rows.push(query_row_from_fragment(fragment_text, "curl:url", id));
        }
    }
    (base, rows, next)
}

fn query_raw_matches(row: &KeyValueRow) -> bool {
    let Some(raw) = &row.raw else {
        return false;
    };
    if raw.is_empty() {
        return row.name.is_empty() && row.value.is_empty() && row.has_equals.is_none();
    }
    let (name, value, has_equals) = match raw.find('=') {
        Some(index) => (
            decode_query_component(&raw[..index]),
            decode_query_component(&raw[index + 1..]),
            true,
        ),
        None => (decode_query_component(raw), String::new(), false),
    };
    row.name == name
        && row.value == value
        && (row.has_equals.is_none() || row.has_equals == Some(has_equals))
}

fn cookie_raw_matches(row: &KeyValueRow) -> bool {
    let Some(raw) = &row.raw else {
        return false;
    };
    if raw.is_empty() {
        return row.name.is_empty() && row.value.is_empty();
    }
    let (name, value, has_equals) = match raw.find('=') {
        Some(index) => (&raw[..index], &raw[index + 1..], true),
        None => (raw.as_str(), "", false),
    };
    row.name == name
        && row.value == value
        && (row.has_equals.is_none() || row.has_equals == Some(has_equals))
}

fn row_blank(row: &KeyValueRow) -> bool {
    row.raw.is_none() && row.name.is_empty() && row.value.is_empty()
}

fn query_row_actual(
    row: &KeyValueRow,
    name_field: &str,
    value_field: &str,
    rid: Option<&str>,
    expander: &mut Expander,
    errors: &mut Vec<FieldIssue>,
) -> Option<String> {
    if row_blank(row) {
        return None;
    }
    if let Some(raw) = &row.raw {
        if query_raw_matches(row) {
            if raw.contains("{{") {
                return Some(render_raw_fragment_actual(
                    raw,
                    RawFragmentContext::Query,
                    expander,
                    value_field,
                    rid,
                    errors,
                ));
            }
            return Some(raw.clone());
        }
    }
    let name = render_encoded_actual(&row.name, expander, name_field, rid, errors);
    let value = render_encoded_actual(&row.value, expander, value_field, rid, errors);
    let has_equals = row.has_equals.unwrap_or(true);
    Some(if has_equals {
        format!("{name}={value}")
    } else if name.is_empty() {
        value
    } else {
        name
    })
}

fn query_row_template(row: &KeyValueRow) -> Option<String> {
    if row_blank(row) {
        return None;
    }
    if let Some(raw) = &row.raw {
        if query_raw_matches(row) {
            return Some(raw.clone());
        }
    }
    let name = render_encoded_template_export(&row.name);
    let value = render_encoded_template_export(&row.value);
    let has_equals = row.has_equals.unwrap_or(true);
    Some(if has_equals {
        format!("{name}={value}")
    } else if name.is_empty() {
        value
    } else {
        name
    })
}

fn cookie_row_actual(
    row: &KeyValueRow,
    name_field: &str,
    value_field: &str,
    rid: Option<&str>,
    expander: &mut Expander,
    errors: &mut Vec<FieldIssue>,
) -> Option<String> {
    if row_blank(row) {
        return None;
    }
    if let Some(raw) = &row.raw {
        if cookie_raw_matches(row) {
            if raw.contains("{{") {
                return Some(render_raw_fragment_actual(
                    raw,
                    RawFragmentContext::Cookie,
                    expander,
                    value_field,
                    rid,
                    errors,
                ));
            }
            return Some(raw.clone());
        }
    }
    let name = render_encoded_actual(&row.name, expander, name_field, rid, errors);
    let value = render_encoded_actual(&row.value, expander, value_field, rid, errors);
    let has_equals = row.has_equals.unwrap_or(true);
    Some(if has_equals {
        format!("{name}={value}")
    } else if name.is_empty() {
        value
    } else {
        name
    })
}

fn cookie_row_template(row: &KeyValueRow) -> Option<String> {
    if row_blank(row) {
        return None;
    }
    if let Some(raw) = &row.raw {
        if cookie_raw_matches(row) {
            if raw.contains("{{") {
                return Some(render_raw_fragment_template(raw, RawFragmentContext::Cookie));
            }
            return Some(raw.clone());
        }
    }
    let name = render_encoded_template_export(&row.name);
    let value = render_encoded_template_export(&row.value);
    let has_equals = row.has_equals.unwrap_or(true);
    Some(if has_equals {
        format!("{name}={value}")
    } else if name.is_empty() {
        value
    } else {
        name
    })
}

/// 表单实际片段：名称不编码（与旧 `--data-urlencode` 一致），值按 `encodeURIComponent` 编码一次。
fn form_row_actual(
    row: &KeyValueRow,
    name_field: &str,
    value_field: &str,
    rid: Option<&str>,
    expander: &mut Expander,
    errors: &mut Vec<FieldIssue>,
) -> Option<String> {
    if row_blank(row) {
        return None;
    }
    let has_equals = row.has_equals.unwrap_or(true);
    let name = render_plain_actual(&row.name, expander, name_field, rid, errors);
    let value = render_encoded_actual(&row.value, expander, value_field, rid, errors);
    Some(if has_equals {
        format!("{name}={value}")
    } else if name.is_empty() {
        value
    } else {
        name
    })
}

/// 表单模板片段：保留原始未编码文本与可见的 `{{name}}`；`--data-urlencode` 会再编码一次。
fn form_row_template(row: &KeyValueRow) -> Option<String> {
    if row_blank(row) {
        return None;
    }
    let has_equals = row.has_equals.unwrap_or(true);
    let name = render_plain_template_export(&row.name);
    let value = render_plain_template_export(&row.value);
    Some(if has_equals {
        format!("{name}={value}")
    } else if name.is_empty() {
        // `--data-urlencode '=a=b'`：前导 `=` 表示「只编码值、不带名字」。漏掉 `=` 会被
        // 再导入成 `name=a, value=b`，正文从 `a%3Db` 变成 `a=b`，所以模板必须保留它。
        format!("={value}")
    } else {
        name
    })
}

fn header_template_string(row: &KeyValueRow) -> String {
    if let Some(raw) = &row.raw {
        if let Ok(entry) = parse_header_line(raw) {
            if entry.name == row.name && entry.value == row.value {
                return raw.clone();
            }
        }
    }
    format!(
        "{}: {}",
        render_plain_template_export(&row.name),
        render_plain_template_export(&row.value)
    )
}

// ---------------------------------------------------------------------------
// 旧 Header 合并规则（与 curl_parser::HeaderMap 行为一致）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct OrderedHeaders {
    entries: Vec<HeaderPair>,
}

enum AddEffect {
    Inserted,
    Replaced,
    Merged {
        separator: &'static str,
        was_empty: bool,
    },
}

impl OrderedHeaders {
    fn index_of(&self, key: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.name.eq_ignore_ascii_case(key))
    }

    fn has(&self, key: &str) -> bool {
        self.index_of(key).is_some()
    }

    fn add(&mut self, name: &str, value: String) -> AddEffect {
        let key = name.to_lowercase();
        match self.index_of(&key) {
            None => {
                self.entries.push(HeaderPair {
                    name: name.to_string(),
                    value,
                });
                AddEffect::Inserted
            }
            Some(index) => {
                if SINGLE_VALUE_HEADERS.contains(&key.as_str()) {
                    self.entries[index] = HeaderPair {
                        name: name.to_string(),
                        value,
                    };
                    return AddEffect::Replaced;
                }
                let separator = if key == "cookie" { "; " } else { ", " };
                let existing = &mut self.entries[index];
                let was_empty = existing.value.is_empty();
                existing.value = if was_empty {
                    value
                } else {
                    format!("{}{}{}", existing.value, separator, value)
                };
                AddEffect::Merged {
                    separator,
                    was_empty,
                }
            }
        }
    }
}

/// 校验一个最终 Header（名称 + 值）。返回 false 时已写入 errors。
fn validate_header_pair(
    name: &str,
    value: &str,
    name_field: &str,
    value_field: &str,
    rid: Option<&str>,
    errors: &mut Vec<FieldIssue>,
) -> bool {
    if name.contains('\r') || name.contains('\n') {
        errors.push(issue(
            "HEADER_NEWLINE",
            name_field,
            "Header 名称不能包含换行",
            None,
            rid,
        ));
        return false;
    }
    if value.contains('\r') || value.contains('\n') {
        errors.push(issue(
            "HEADER_NEWLINE",
            value_field,
            "Header 值不能包含换行（Header 值不做编码，换行会破坏请求头）",
            Some("可改用变量并在目标字段中处理换行，或删除换行".to_string()),
            rid,
        ));
        return false;
    }
    if ::http::header::HeaderName::try_from(name).is_err() {
        errors.push(issue(
            "HEADER_NAME_INVALID",
            name_field,
            "Header 名称包含非法字符",
            Some("Header 名称只能使用 token 字符".to_string()),
            rid,
        ));
        return false;
    }
    if ::http::header::HeaderValue::try_from(value).is_err() {
        errors.push(issue(
            "HEADER_VALUE_INVALID",
            value_field,
            "Header 值包含非法字符",
            Some("Header 值只允许可见 ASCII 字符、空格与制表符".to_string()),
            rid,
        ));
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// 预览解析
// ---------------------------------------------------------------------------

fn options_to_request_options(options: &ResolvedOptions) -> RequestOptions {
    RequestOptions {
        insecure: options.insecure,
        redirect: options.redirect,
        timeout_ms: options.timeout_ms,
        proxy: options.proxy.clone(),
        proxy_authorization: options.proxy_authorization.clone(),
    }
}

/// 把已解析请求映射回旧执行器的 `RequestSpec`（主/前置/通知通用）。
pub fn resolved_to_spec(resolved: &ResolvedRequest) -> RequestSpec {
    let mut headers = JsonMap::new();
    for pair in &resolved.headers {
        headers.insert(pair.name.clone(), Json::String(pair.value.clone()));
    }
    let request_options = options_to_request_options(&resolved.options);
    RequestSpec {
        url: resolved.url.clone(),
        method: resolved.method.clone(),
        headers,
        body: resolved.body.clone(),
        options: if request_options == RequestOptions::default() {
            None
        } else {
            Some(request_options)
        },
    }
}

/// 已解析请求的 `RequestOptions`（与 `RequestSpec.options` 同形；字段全空时也返回 `Some` 等价结构）。
pub fn resolved_request_options(resolved: &ResolvedRequest) -> RequestOptions {
    options_to_request_options(&resolved.options)
}

fn resolve_http(
    http: &HttpDraft,
    prefix: &str,
    expander: &mut Expander,
    errors: &mut Vec<FieldIssue>,
    warnings: &mut Vec<FieldIssue>,
) -> ResolvedRequest {
    let pid = |rest: &str| -> String { format!("{prefix}.{rest}") };

    // 1. 方法
    let raw_method = http.method.trim();
    let method = match validate_method(raw_method) {
        Ok(method) => method,
        Err(error) => {
            errors.push(issue(
                "INVALID_METHOD",
                pid("method"),
                error.0,
                Some("请求方法应为 GET、POST 等大写字母/数字组合".to_string()),
                None,
            ));
            let upper = raw_method.to_uppercase();
            if upper.is_empty() {
                "GET".to_string()
            } else {
                upper
            }
        }
    };

    // 2. 请求体（先于 Header：隐式 Content-Type 依赖正文类型）
    let mut body_kind: Option<BodyKind> = None;
    let body: Option<String> = match http.body.kind {
        BodyKind::None | BodyKind::Unknown => None,
        BodyKind::Raw => {
            body_kind = Some(BodyKind::Raw);
            Some(render_plain_actual(
                &http.body.text,
                expander,
                &pid("body.text"),
                None,
                errors,
            ))
        }
        BodyKind::Json => {
            body_kind = Some(BodyKind::Json);
            let (rendered, had_placeholder) = render_json_body_actual(
                &http.body.text,
                expander,
                &pid("body.text"),
                None,
                errors,
            );
            if serde_json::from_str::<Json>(&rendered).is_err() {
                let invalid = issue(
                    "JSON_INVALID",
                    pid("body.text"),
                    "JSON 正文不是有效 JSON，已保留原文；请检查引号、逗号与占位符写法",
                    Some("字符串外的变量按声明类型写入原始 JSON；字符串内的变量会做 JSON 转义".to_string()),
                    None,
                );
                if had_placeholder {
                    // 实际插入了变量后仍不是合法 JSON：必须阻止发送，不能只当 warning。
                    errors.push(invalid);
                } else {
                    warnings.push(invalid);
                }
            }
            Some(rendered)
        }
        BodyKind::Form => {
            body_kind = Some(BodyKind::Form);
            let mut fragments: Vec<String> = Vec::new();
            for (index, row) in http.body.form.iter().enumerate() {
                if !row.enabled {
                    continue;
                }
                let rid = row_id(row);
                let base = format!("body.form[{index}]");
                if let Some(fragment) = form_row_actual(
                    row,
                    &pid(&format!("{base}.name")),
                    &pid(&format!("{base}.value")),
                    rid.as_deref(),
                    expander,
                    errors,
                ) {
                    fragments.push(fragment);
                }
            }
            Some(fragments.join("&"))
        }
    };
    if body.is_some() && (method == "GET" || method == "HEAD") {
        errors.push(issue(
            "BODY_NOT_ALLOWED",
            pid("body"),
            format!("{method} 请求不能携带请求体"),
            Some("请改用 POST 或移除请求体".to_string()),
            None,
        ));
    }

    // 3. URL 与 Query
    let url_error_mark = errors.len();
    let actual_base = render_url_path_actual(
        http.url.trim(),
        expander,
        &pid("url"),
        None,
        errors,
    );
    let mut actual_query: Vec<String> = Vec::new();
    for (index, row) in http.query.iter().enumerate() {
        if !row.enabled {
            continue;
        }
        let rid = row_id(row);
        let base = format!("query[{index}]");
        if let Some(actual) = query_row_actual(
            row,
            &pid(&format!("{base}.name")),
            &pid(&format!("{base}.value")),
            rid.as_deref(),
            expander,
            errors,
        ) {
            actual_query.push(actual);
        }
    }
    let actual_full = crate::curl_parser::encode_url_for_request(&compose_url(
        &actual_base,
        &actual_query.join("&"),
    ));
    if errors.len() == url_error_mark {
        if actual_full.trim().is_empty() {
            errors.push(issue("URL_REQUIRED", pid("url"), "请填写 URL", None, None));
        } else if let Err(error) = validate_url(&actual_full) {
            errors.push(issue(
                "INVALID_URL",
                pid("url"),
                error.0,
                Some("只支持 http/https；变量替换值会在对应字段编码一次".to_string()),
                None,
            ));
        }
    }

    // 4. Header 行 + 旧合并规则 + 计划
    let mut headers = OrderedHeaders::default();
    let mut plan: Vec<HeaderPlanRow> = Vec::new();
    let mut row_plan_pos: Vec<usize> = Vec::with_capacity(http.headers.len());
    let mut last_row_for_name: HashMap<String, usize> = HashMap::new();

    for (index, row) in http.headers.iter().enumerate() {
        let rid = row_id(row);
        let plan_pos = plan.len();
        if !row.enabled {
            plan.push(HeaderPlanRow {
                row_id: rid,
                name: row.name.clone(),
                value: row.value.clone(),
                action: HeaderAction::Ignored,
                reason: "已禁用，不参与发送或导出".to_string(),
            });
            row_plan_pos.push(plan_pos);
            continue;
        }
        if row.name.trim().is_empty() && row.value.is_empty() && row.raw.is_none() {
            errors.push(issue(
                "HEADER_NAME_REQUIRED",
                pid(&format!("headers[{index}].name")),
                "Header 名称不能为空",
                None,
                rid.as_deref(),
            ));
            plan.push(HeaderPlanRow {
                row_id: rid,
                name: row.name.clone(),
                value: row.value.clone(),
                action: HeaderAction::Ignored,
                reason: "Header 名称为空，未发送".to_string(),
            });
            row_plan_pos.push(plan_pos);
            continue;
        }
        let base = format!("headers[{index}]");
        let name = render_plain_actual(
            &row.name,
            expander,
            &pid(&format!("{base}.name")),
            rid.as_deref(),
            errors,
        );
        let value = render_plain_actual(
            &row.value,
            expander,
            &pid(&format!("{base}.value")),
            rid.as_deref(),
            errors,
        );
        if !validate_header_pair(
            &name,
            &value,
            &pid(&format!("{base}.name")),
            &pid(&format!("{base}.value")),
            rid.as_deref(),
            errors,
        ) {
            plan.push(HeaderPlanRow {
                row_id: rid,
                name,
                value,
                action: HeaderAction::Ignored,
                reason: "Header 无效，未发送".to_string(),
            });
            row_plan_pos.push(plan_pos);
            continue;
        }
        let key = name.to_lowercase();
        let is_implicit_row = row.source.as_deref() == Some("curl:implicit");
        match headers.add(&name, value.clone()) {
            AddEffect::Inserted => {
                plan.push(HeaderPlanRow {
                    row_id: rid,
                    name: name.clone(),
                    value: value.clone(),
                    action: if is_implicit_row {
                        HeaderAction::Implicit
                    } else {
                        HeaderAction::Sent
                    },
                    reason: if is_implicit_row {
                        "旧解析规则自动补充的请求头".to_string()
                    } else {
                        "按原顺序发送".to_string()
                    },
                });
            }
            AddEffect::Replaced => {
                if let Some(previous) = last_row_for_name.get(&key).copied() {
                    if let Some(entry) = plan.get_mut(previous) {
                        entry.action = HeaderAction::Overridden;
                        entry.reason = format!(
                            "同名单值 Header 以后出现的第 {} 行为准（前值被覆盖）",
                            index + 1
                        );
                    }
                }
                plan.push(HeaderPlanRow {
                    row_id: rid,
                    name: name.clone(),
                    value: value.clone(),
                    action: HeaderAction::Sent,
                    reason: "覆盖了此前的同名单值 Header".to_string(),
                });
            }
            AddEffect::Merged {
                separator,
                was_empty,
            } => {
                if let Some(previous) = last_row_for_name.get(&key).copied() {
                    if let Some(entry) = plan.get_mut(previous) {
                        entry.action = HeaderAction::Merged;
                        entry.reason = if separator == "; " {
                            "同名 Cookie Header 按旧规则以「; 」合并（最终值见生效请求头）"
                                .to_string()
                        } else {
                            "同名 Header 按旧规则以「, 」合并（最终值见生效请求头）"
                                .to_string()
                        };
                    }
                }
                plan.push(HeaderPlanRow {
                    row_id: rid,
                    name: name.clone(),
                    value: value.clone(),
                    action: HeaderAction::Merged,
                    reason: if was_empty {
                        "前一行值为空，按旧规则直接取本行值".to_string()
                    } else {
                        format!("按旧规则以「{separator}」合并到同名请求头")
                    },
                });
            }
        }
        last_row_for_name.insert(key, plan.len() - 1);
        row_plan_pos.push(plan_pos);
    }

    // 5. Cookie 行：合并进显式 Cookie 头（显式在前），多项以「; 」连接
    let explicit_cookie_positions: Vec<usize> = http
        .headers
        .iter()
        .enumerate()
        .filter(|(_, row)| row.enabled && row.name.trim().eq_ignore_ascii_case("cookie"))
        .filter_map(|(index, _)| row_plan_pos.get(index).copied())
        .collect();
    let explicit_cookie_enabled = !explicit_cookie_positions.is_empty();
    let mut cookie_plan_positions: Vec<usize> = Vec::new();
    let mut cookie_applied = 0usize;
    for (index, row) in http.cookies.iter().enumerate() {
        let rid = row_id(row);
        if !row.enabled {
            plan.push(HeaderPlanRow {
                row_id: rid,
                name: row.name.clone(),
                value: row.value.clone(),
                action: HeaderAction::Ignored,
                reason: "已禁用，不参与发送或导出".to_string(),
            });
            cookie_plan_positions.push(plan.len() - 1);
            continue;
        }
        let base = format!("cookies[{index}]");
        let Some(fragment) = cookie_row_actual(
            row,
            &pid(&format!("{base}.name")),
            &pid(&format!("{base}.value")),
            rid.as_deref(),
            expander,
            errors,
        ) else {
            plan.push(HeaderPlanRow {
                row_id: rid,
                name: row.name.clone(),
                value: row.value.clone(),
                action: HeaderAction::Ignored,
                reason: "空 Cookie 行，已忽略".to_string(),
            });
            cookie_plan_positions.push(plan.len() - 1);
            continue;
        };
        let line_field = pid(&format!("{base}.value"));
        if fragment.contains('\r') || fragment.contains('\n') {
            errors.push(issue(
                "HEADER_NEWLINE",
                &line_field,
                "Cookie 值不能包含换行（Cookie 会写入 Cookie 请求头）",
                None,
                rid.as_deref(),
            ));
            plan.push(HeaderPlanRow {
                row_id: rid,
                name: "Cookie".to_string(),
                value: fragment,
                action: HeaderAction::Ignored,
                reason: "Cookie 含换行，未发送".to_string(),
            });
            cookie_plan_positions.push(plan.len() - 1);
            continue;
        }
        if ::http::header::HeaderValue::try_from(fragment.as_str()).is_err() {
            errors.push(issue(
                "HEADER_VALUE_INVALID",
                &line_field,
                "Cookie 值包含非法字符",
                Some("Cookie 会写入 Cookie 请求头，只允许可见 ASCII 字符、空格与制表符".to_string()),
                rid.as_deref(),
            ));
            plan.push(HeaderPlanRow {
                row_id: rid,
                name: "Cookie".to_string(),
                value: fragment,
                action: HeaderAction::Ignored,
                reason: "Cookie 值无效，未发送".to_string(),
            });
            cookie_plan_positions.push(plan.len() - 1);
            continue;
        }
        let effect = headers.add("Cookie", fragment.clone());
        cookie_applied += 1;
        match effect {
            AddEffect::Inserted => {
                plan.push(HeaderPlanRow {
                    row_id: rid,
                    name: "Cookie".to_string(),
                    value: fragment,
                    action: HeaderAction::Sent,
                    reason: "Cookie 行写入 Cookie 请求头".to_string(),
                });
            }
            _ => {
                plan.push(HeaderPlanRow {
                    row_id: rid,
                    name: "Cookie".to_string(),
                    value: fragment,
                    action: HeaderAction::Merged,
                    reason: "按「; 」合并到 Cookie 请求头（显式 Cookie 头在前，Cookie 行在后）"
                        .to_string(),
                });
            }
        }
        cookie_plan_positions.push(plan.len() - 1);
    }
    if cookie_applied > 0 {
        if explicit_cookie_enabled {
            for position in &explicit_cookie_positions {
                if let Some(entry) = plan.get_mut(*position) {
                    if entry.action == HeaderAction::Sent {
                        entry.action = HeaderAction::Merged;
                        entry.reason = "与 Cookie 行按「; 」合并（显式 Cookie 头在前）".to_string();
                    }
                }
            }
        }
        if cookie_applied > 1 {
            if let Some(first) = cookie_plan_positions.first().copied() {
                if let Some(entry) = plan.get_mut(first) {
                    if entry.action == HeaderAction::Sent {
                        entry.action = HeaderAction::Merged;
                        entry.reason = "多个 Cookie 行按「; 」合并为一个 Cookie 请求头".to_string();
                    }
                }
            }
        }
    }

    // 6. 认证快捷配置：显式同名 Header 优先；否则作为隐式 Authorization / 自定义头补充
    match http.auth.kind {
        AuthKind::None | AuthKind::Unknown => {}
        AuthKind::Bearer => {
            let token = render_plain_actual(
                &http.auth.token,
                expander,
                &pid("auth.token"),
                None,
                errors,
            );
            let value = format!("Bearer {token}");
            if headers.has("Authorization") {
                plan.push(HeaderPlanRow {
                    row_id: None,
                    name: "Authorization".to_string(),
                    value,
                    action: HeaderAction::Ignored,
                    reason: "显式 Authorization 请求头优先，认证快捷配置未发送".to_string(),
                });
            } else if validate_header_pair(
                "Authorization",
                &value,
                &pid("auth.token"),
                &pid("auth.token"),
                None,
                errors,
            ) {
                headers.add("Authorization", value.clone());
                plan.push(HeaderPlanRow {
                    row_id: None,
                    name: "Authorization".to_string(),
                    value,
                    action: HeaderAction::Implicit,
                    reason: "由认证快捷配置补充（Bearer）".to_string(),
                });
            } else {
                plan.push(HeaderPlanRow {
                    row_id: None,
                    name: "Authorization".to_string(),
                    value,
                    action: HeaderAction::Ignored,
                    reason: "Bearer 认证值无效，未发送".to_string(),
                });
            }
        }
        AuthKind::Basic => {
            let username = render_plain_actual(
                &http.auth.username,
                expander,
                &pid("auth.username"),
                None,
                errors,
            );
            let password = render_plain_actual(
                &http.auth.password,
                expander,
                &pid("auth.password"),
                None,
                errors,
            );
            let value = basic_auth(&format!("{username}:{password}"));
            if headers.has("Authorization") {
                plan.push(HeaderPlanRow {
                    row_id: None,
                    name: "Authorization".to_string(),
                    value,
                    action: HeaderAction::Ignored,
                    reason: "显式 Authorization 请求头优先，认证快捷配置未发送".to_string(),
                });
            } else {
                headers.add("Authorization", value.clone());
                plan.push(HeaderPlanRow {
                    row_id: None,
                    name: "Authorization".to_string(),
                    value,
                    action: HeaderAction::Implicit,
                    reason: "由认证快捷配置补充（Basic）".to_string(),
                });
            }
        }
        AuthKind::Custom => {
            let name = render_plain_actual(
                &http.auth.custom_header_name,
                expander,
                &pid("auth.customHeaderName"),
                None,
                errors,
            );
            let value = render_plain_actual(
                &http.auth.custom_header_value,
                expander,
                &pid("auth.customHeaderValue"),
                None,
                errors,
            );
            if name.trim().is_empty() {
                errors.push(issue(
                    "AUTH_HEADER_NAME_REQUIRED",
                    pid("auth.customHeaderName"),
                    "自定义认证头名称不能为空",
                    None,
                    None,
                ));
                plan.push(HeaderPlanRow {
                    row_id: None,
                    name,
                    value,
                    action: HeaderAction::Ignored,
                    reason: "自定义认证头名称为空，未发送".to_string(),
                });
            } else if headers.has(&name) {
                plan.push(HeaderPlanRow {
                    row_id: None,
                    name,
                    value,
                    action: HeaderAction::Ignored,
                    reason: "显式同名请求头优先，认证快捷配置未发送".to_string(),
                });
            } else if validate_header_pair(
                &name,
                &value,
                &pid("auth.customHeaderName"),
                &pid("auth.customHeaderValue"),
                None,
                errors,
            ) {
                headers.add(&name, value.clone());
                plan.push(HeaderPlanRow {
                    row_id: None,
                    name,
                    value,
                    action: HeaderAction::Implicit,
                    reason: "由认证快捷配置补充（自定义头）".to_string(),
                });
            } else {
                plan.push(HeaderPlanRow {
                    row_id: None,
                    name,
                    value,
                    action: HeaderAction::Ignored,
                    reason: "自定义认证头无效，未发送".to_string(),
                });
            }
        }
    }

    // 7. 隐式 Content-Type（旧解析规则）。旧结构化任务没有“隐式补充”概念，保持原样。
    let legacy_structured = http.source == DraftSource::Task && http.raw_curl.is_none();
    if !legacy_structured {
        if let Some(kind) = body_kind {
            let content_type = match kind {
                BodyKind::Json => Some(("application/json", "请求体为 JSON，按旧规则补充 Content-Type: application/json")),
                BodyKind::Raw | BodyKind::Form => Some((
                    "application/x-www-form-urlencoded",
                    "请求体按旧规则补充 Content-Type: application/x-www-form-urlencoded",
                )),
                _ => None,
            };
            if let Some((content_type, reason)) = content_type {
                let suppressed = http
                    .headers
                    .iter()
                    .any(|row| !row.enabled && row.name.trim().eq_ignore_ascii_case("content-type"));
                if !headers.has("content-type") && !suppressed {
                    headers.add("Content-Type", content_type.to_string());
                    plan.push(HeaderPlanRow {
                        row_id: None,
                        name: "Content-Type".to_string(),
                        value: content_type.to_string(),
                        action: HeaderAction::Implicit,
                        reason: reason.to_string(),
                    });
                }
            }
        }
    }

    // 8. 高级选项
    let resolved_insecure = http.options.insecure;
    let resolved_redirect = match http.options.follow_redirects {
        Some(true) => Some(RedirectMode::Follow),
        Some(false) => Some(RedirectMode::Manual),
        None => None,
    };
    let mut resolved_timeout: Option<i64> = None;
    match http.options.timeout_ms {
        Some(ms) if ms < 0 => {
            errors.push(issue(
                "OPTIONS_TIMEOUT",
                pid("options.timeoutMs"),
                "超时时间不能为负数",
                Some("timeoutMs 为毫秒；0 表示不限制".to_string()),
                None,
            ));
        }
        Some(ms) => resolved_timeout = Some(ms),
        None => {}
    }
    let raw_proxy = http.options.proxy.trim();
    let raw_proxy_auth = http.options.proxy_authorization.trim();
    let mut resolved_proxy: Option<String> = None;
    let mut resolved_proxy_auth: Option<String> = None;
    if raw_proxy.is_empty() {
        if !raw_proxy_auth.is_empty() {
            errors.push(issue(
                "PROXY_AUTH_WITHOUT_PROXY",
                pid("options.proxyAuthorization"),
                "设置代理认证时必须同时填写代理地址",
                None,
                None,
            ));
        }
    } else if raw_proxy == "direct" {
        resolved_proxy = Some("direct".to_string());
    } else {
        match validate_proxy(raw_proxy) {
            Ok(validated) => {
                resolved_proxy = Some(validated.url);
                resolved_proxy_auth = if !raw_proxy_auth.is_empty() {
                    Some(raw_proxy_auth.to_string())
                } else {
                    validated.authorization
                };
            }
            Err(error) => {
                errors.push(issue(
                    "INVALID_PROXY",
                    pid("options.proxy"),
                    error.0,
                    Some("代理只支持 http/https；未写协议时按 http:// 处理".to_string()),
                    None,
                ));
                resolved_proxy = Some(raw_proxy.to_string());
                if !raw_proxy_auth.is_empty() {
                    resolved_proxy_auth = Some(raw_proxy_auth.to_string());
                }
            }
        }
    }

    if body.is_some() && !headers.has("content-type") {
        warnings.push(issue(
            "CURL_EXPORT_LOSS",
            pid("body"),
            "请求体没有 Content-Type 请求头；cURL 重新导入时旧解析规则会自动补充 Content-Type，导出结果无法完全无损",
            Some("请添加或启用 Content-Type 请求头后再复制 cURL".to_string()),
            None,
        ));
    }

    let resolved_options = ResolvedOptions {
        insecure: resolved_insecure,
        redirect: resolved_redirect,
        timeout_ms: resolved_timeout,
        proxy: resolved_proxy.clone(),
        proxy_authorization: resolved_proxy_auth.clone(),
    };
    let request_options = options_to_request_options(&resolved_options);

    let mut header_map = JsonMap::new();
    for pair in &headers.entries {
        header_map.insert(pair.name.clone(), Json::String(pair.value.clone()));
    }
    let spec = RequestSpec {
        url: actual_full.clone(),
        method: method.clone(),
        headers: header_map,
        body: body.clone(),
        options: if request_options == RequestOptions::default() {
            None
        } else {
            Some(request_options)
        },
    };

    let (actual_curl, mut actual_warnings) = render_actual_curl(&spec);
    let (template_curl, mut template_warnings) = render_template_curl(http);
    warnings.append(&mut actual_warnings);
    warnings.append(&mut template_warnings);

    ResolvedRequest {
        method,
        url: actual_full,
        headers: headers.entries,
        body,
        options: resolved_options,
        header_plan: plan,
        actual_curl,
        template_curl,
    }
}

/// 解析一份完整草稿：主请求 + 已启用的前置/通知，展开变量并输出最终配置与导出文本。
///
/// 纯函数：不访问 DB、不发网络。`errors` 非空时 `ok=false`，但 `main` 仍尽量给出 best-effort 结果
/// 供界面定位；发送方必须检查 `ok`。
pub fn preview_draft(draft: &RequestDraft, context: &VariableContext) -> PreviewResponse {
    let (effective, mut errors) = build_effective_variables(draft, context);
    let mut warnings: Vec<FieldIssue> = Vec::new();
    let mut expander = Expander::new(&effective);

    let main = resolve_http(&draft.http, "http", &mut expander, &mut errors, &mut warnings);

    let precheck = if draft.precheck_enabled {
        match &draft.precheck {
            Some(http) => Some(resolve_http(
                http,
                "precheck",
                &mut expander,
                &mut errors,
                &mut warnings,
            )),
            None => None,
        }
    } else {
        None
    };

    let notify = if draft.notify_enabled {
        match &draft.notify {
            Some(http) => Some(resolve_http(
                http,
                "notify",
                &mut expander,
                &mut errors,
                &mut warnings,
            )),
            None => {
                errors.push(issue(
                    "NOTIFY_REQUIRED",
                    "notify",
                    "启用通知时必须配置通知请求",
                    None,
                    None,
                ));
                None
            }
        }
    } else {
        None
    };

    let variables = expander.used_entries();
    let (environment_id, environment_name, taken_at) = match &context.snapshot {
        Some(snapshot) => (
            snapshot.environment_id.clone(),
            snapshot.environment_name.clone(),
            if snapshot.taken_at > 0 {
                snapshot.taken_at
            } else {
                now_ms()
            },
        ),
        None => (
            context.environment_id.clone(),
            context.environment_name.clone(),
            now_ms(),
        ),
    };
    let variable_snapshot = VariableSnapshot {
        environment_id,
        environment_name,
        entries: variables.clone(),
        taken_at,
    };

    dedupe_issues(&mut errors);
    dedupe_issues(&mut warnings);
    let ok = errors.is_empty();
    PreviewResponse {
        ok,
        main: Some(main),
        precheck,
        notify,
        variables,
        warnings,
        errors,
        variable_snapshot,
    }
}

/// 把草稿固化为任务字段：`preview.ok` 才成功；返回主/前置/通知的已解析请求与判定字段。
pub fn draft_to_task_fields(
    draft: &RequestDraft,
    context: &VariableContext,
) -> Result<TaskDraftFields, Vec<FieldIssue>> {
    let preview = preview_draft(draft, context);
    if !preview.ok {
        return Err(preview.errors);
    }
    let Some(main) = preview.main else {
        return Err(vec![issue(
            "MAIN_REQUEST_MISSING",
            "http",
            "主请求无法解析",
            None,
            None,
        )]);
    };
    let precheck = if draft.precheck_enabled {
        preview.precheck
    } else {
        None
    };
    let notify = if draft.notify_enabled {
        preview.notify
    } else {
        None
    };
    Ok(TaskDraftFields {
        main,
        precheck,
        notify,
        precheck_enabled: draft.precheck_enabled,
        notify_enabled: draft.notify_enabled,
        conditions: draft.conditions.clone(),
        expect_status: draft.expect_status.clone(),
        expect_body: draft.expect_body.clone(),
        expect_expr: draft.expect_expr.clone(),
    })
}

// ---------------------------------------------------------------------------
// cURL 导出（Bash 单引号风格；实际 cURL 从 RequestSpec 生成，模板 cURL 从 HttpDraft 生成）
// ---------------------------------------------------------------------------

/// Bash 单引号转义：引号、反斜杠、换行、`$`、反引号在单引号内都是字面量；`'` 写成 `'\''`。
fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

const MAX_CURL_TIMEOUT_MS: i64 = 24 * 60 * 60 * 1000;

fn timeout_seconds_text(milliseconds: i64) -> String {
    if milliseconds % 1000 == 0 {
        format!("{}", milliseconds / 1000)
    } else {
        let text = format!("{:.3}", milliseconds as f64 / 1000.0);
        let trimmed = text.trim_end_matches('0').trim_end_matches('.');
        if trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

/// Basic 代理认证 → `--proxy-user` 可用的 `user:pass`；非 Basic 或无法解码返回 None。
fn proxy_user_from_authorization(authorization: &str) -> Option<String> {
    let encoded = authorization.trim().strip_prefix("Basic ")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    if text.contains(':') {
        Some(text)
    } else {
        None
    }
}

fn push_proxy_warning(warnings: &mut Vec<FieldIssue>, field: &str, message: impl Into<String>) {
    warnings.push(issue(
        "CURL_EXPORT_PROXY",
        field,
        message,
        Some("可用 --proxy-user 表达 Basic 代理认证；其他认证方式无法在 cURL 中无损表达".to_string()),
        None,
    ));
}

#[allow(clippy::too_many_arguments)]
fn render_options_parts(
    insecure: Option<bool>,
    redirect: Option<RedirectMode>,
    timeout_ms: Option<i64>,
    proxy: Option<&str>,
    proxy_authorization: Option<&str>,
    warnings: &mut Vec<FieldIssue>,
) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    match insecure {
        Some(true) => parts.push("-k".to_string()),
        Some(false) => parts.push("--no-insecure".to_string()),
        None => {}
    }
    match redirect {
        Some(RedirectMode::Follow) => parts.push("-L".to_string()),
        Some(RedirectMode::Manual) => parts.push("--no-location".to_string()),
        None => {}
    }
    if let Some(milliseconds) = timeout_ms {
        if milliseconds < 0 {
            warnings.push(issue(
                "CURL_EXPORT_TIMEOUT",
                "options.timeoutMs",
                "超时时间为负数，无法导出到 cURL",
                Some("timeoutMs 必须 >= 0".to_string()),
                None,
            ));
        } else {
            if milliseconds > MAX_CURL_TIMEOUT_MS {
                warnings.push(issue(
                    "CURL_EXPORT_TIMEOUT",
                    "options.timeoutMs",
                    "超时超过 24 小时，cURL 的 --max-time 上限为 86400 秒，导出值已截断到 24 小时",
                    Some("执行仍使用原超时值；仅导出的 cURL 文本被截断".to_string()),
                    None,
                ));
            }
            let clamped = milliseconds.min(MAX_CURL_TIMEOUT_MS);
            parts.push("--max-time".to_string());
            parts.push(timeout_seconds_text(clamped));
        }
    }
    let proxy_text = proxy.map(str::trim).unwrap_or("");
    let auth_text = proxy_authorization.map(str::trim).unwrap_or("");
    if !proxy_text.is_empty() {
        if proxy_text == "direct" {
            parts.push("--noproxy".to_string());
            parts.push("'*'".to_string());
        } else {
            match validate_proxy(proxy_text) {
                Ok(validated) => {
                    parts.push("-x".to_string());
                    parts.push(shell_quote(&validated.url));
                    let effective_auth = if !auth_text.is_empty() {
                        Some(auth_text.to_string())
                    } else {
                        validated.authorization
                    };
                    if let Some(authorization) = effective_auth {
                        match proxy_user_from_authorization(&authorization) {
                            Some(user_pass) => {
                                parts.push("--proxy-user".to_string());
                                parts.push(shell_quote(&user_pass));
                            }
                            None => push_proxy_warning(
                                warnings,
                                "options.proxyAuthorization",
                                "代理认证不是可解码的 Basic user:pass，无法在 cURL 中无损表达，已省略",
                            ),
                        }
                    }
                }
                Err(error) => {
                    warnings.push(issue(
                        "CURL_EXPORT_PROXY",
                        "options.proxy",
                        format!("代理地址无法在 cURL 中表达：{}", error.0),
                        None,
                        None,
                    ));
                    parts.push("-x".to_string());
                    parts.push(shell_quote(proxy_text));
                }
            }
        }
    } else if !auth_text.is_empty() {
        push_proxy_warning(
            warnings,
            "options.proxyAuthorization",
            "未设置代理，代理认证无法在 cURL 中无损表达，已省略",
        );
    }
    parts
}

/// 从最终生效的 `RequestSpec` 生成 Bash cURL（应用侧最终配置，不含变量占位符）。
/// 第二个返回值是导出层面的 warnings（无法在 cURL 中无损表达项）。
fn render_actual_curl(spec: &RequestSpec) -> (String, Vec<FieldIssue>) {
    let mut warnings: Vec<FieldIssue> = Vec::new();
    let mut parts: Vec<String> = vec!["curl".to_string()];
    let method = spec.method.trim();
    let method = if method.is_empty() { "GET" } else { method };
    parts.push("-X".to_string());
    parts.push(shell_quote(method));
    for (name, value) in &spec.headers {
        match value {
            Json::String(text) => {
                if name.contains('\r') || name.contains('\n') || text.contains('\r') || text.contains('\n') {
                    warnings.push(issue(
                        "CURL_EXPORT_HEADER",
                        "headers",
                        format!("Header {name} 含换行，导出的 cURL 重新导入时无法保持原值"),
                        None,
                        None,
                    ));
                }
                parts.push("-H".to_string());
                parts.push(shell_quote(&format!("{name}: {text}")));
            }
            other => {
                warnings.push(issue(
                    "CURL_EXPORT_HEADER",
                    "headers",
                    format!("Header {name} 的值不是字符串（收到 {other}），导出时已跳过"),
                    None,
                    None,
                ));
            }
        }
    }
    if let Some(body) = &spec.body {
        parts.push("--data-raw".to_string());
        parts.push(shell_quote(body));
    }
    if let Some(options) = &spec.options {
        parts.extend(render_options_parts(
            options.insecure,
            options.redirect,
            options.timeout_ms,
            options.proxy.as_deref(),
            options.proxy_authorization.as_deref(),
            &mut warnings,
        ));
    }
    if spec.url.trim().is_empty() {
        warnings.push(issue(
            "CURL_EXPORT_URL",
            "http.url",
            "URL 为空，导出的 cURL 无法重新导入",
            None,
            None,
        ));
    }
    parts.push("--".to_string());
    parts.push(shell_quote(&spec.url));
    (parts.join(" "), warnings)
}

/// 从最终生效的 `RequestSpec` 生成 Bash cURL（应用侧最终配置）。
pub fn actual_curl_from_spec(spec: &RequestSpec) -> String {
    render_actual_curl(spec).0
}

fn has_enabled_header(http: &HttpDraft, name: &str) -> bool {
    http.headers
        .iter()
        .any(|row| row.enabled && row.name.trim().eq_ignore_ascii_case(name.trim()))
}

fn has_header_row_any(http: &HttpDraft, name: &str) -> bool {
    http.headers
        .iter()
        .any(|row| row.name.trim().eq_ignore_ascii_case(name.trim()))
}

fn template_url_of_http(http: &HttpDraft) -> String {
    let base = render_url_path_template_export(http.url.trim());
    let mut query_fragments: Vec<String> = Vec::new();
    for row in &http.query {
        if !row.enabled {
            continue;
        }
        if let Some(fragment) = query_row_template(row) {
            query_fragments.push(fragment);
        }
    }
    compose_url(&base, &query_fragments.join("&"))
}

/// 模板 cURL：保留变量占位符，只包含启用项。返回 (cURL, warnings)。
fn render_template_curl(http: &HttpDraft) -> (String, Vec<FieldIssue>) {
    let mut warnings: Vec<FieldIssue> = Vec::new();
    let mut parts: Vec<String> = vec!["curl".to_string()];
    let method = http.method.trim().to_uppercase();
    let method = if method.is_empty() {
        "GET".to_string()
    } else {
        method
    };
    parts.push("-X".to_string());
    parts.push(shell_quote(&method));

    // Header 行
    for row in &http.headers {
        if !row.enabled {
            continue;
        }
        if row.name.trim().is_empty() && row.value.is_empty() && row.raw.is_none() {
            continue;
        }
        parts.push("-H".to_string());
        parts.push(shell_quote(&header_template_string(row)));
    }

    // Cookie 行：沿用 -b（旧解析器要求整段含 '='）；都不含等号时改用显式 Cookie 头。
    let mut cookie_fragments: Vec<String> = Vec::new();
    for row in &http.cookies {
        if !row.enabled {
            continue;
        }
        if let Some(fragment) = cookie_row_template(row) {
            cookie_fragments.push(fragment);
        }
    }
    if !cookie_fragments.is_empty() {
        let joined = cookie_fragments.join("; ");
        if joined.contains('=') {
            parts.push("-b".to_string());
            parts.push(shell_quote(&joined));
        } else {
            warnings.push(issue(
                "CURL_EXPORT_COOKIE",
                "http.cookies",
                "Cookie 行均不含等号，-b 会被旧解析器视为文件路径，已改用显式 Cookie 请求头导出",
                None,
                None,
            ));
            parts.push("-H".to_string());
            parts.push(shell_quote(&format!("Cookie: {joined}")));
        }
    }

    // 认证快捷配置：显式同名 Header 优先时不导出，避免重新导入后改变生效结果。
    match http.auth.kind {
        AuthKind::Bearer => {
            if !has_enabled_header(http, "Authorization") {
                parts.push("--oauth2-bearer".to_string());
                parts.push(shell_quote(&render_plain_template_export(&http.auth.token)));
            }
        }
        AuthKind::Basic => {
            if !has_enabled_header(http, "Authorization") {
                let username = render_plain_template_export(&http.auth.username);
                let password = render_plain_template_export(&http.auth.password);
                parts.push("-u".to_string());
                parts.push(shell_quote(&format!("{username}:{password}")));
            }
        }
        AuthKind::Custom => {
            let name = render_plain_template_export(&http.auth.custom_header_name);
            if !name.trim().is_empty() && !has_enabled_header(http, &name) {
                let value = render_plain_template_export(&http.auth.custom_header_value);
                parts.push("-H".to_string());
                parts.push(shell_quote(&format!("{name}: {value}")));
            }
        }
        AuthKind::None | AuthKind::Unknown => {}
    }

    // 请求体
    match http.body.kind {
        BodyKind::None | BodyKind::Unknown => {}
        BodyKind::Raw => {
            parts.push("--data-raw".to_string());
            parts.push(shell_quote(&http.body.text));
        }
        BodyKind::Json => {
            // 用 --data-raw 导出，避免 --json 额外补充 Accept 改变原请求；
            // 预览会为 JSON 正文隐式补 Content-Type，这里显式补上以保持再导入一致。
            if !has_header_row_any(http, "content-type") {
                let legacy_structured =
                    http.source == DraftSource::Task && http.raw_curl.is_none();
                if !legacy_structured {
                    parts.push("-H".to_string());
                    parts.push(shell_quote("Content-Type: application/json"));
                }
            }
            parts.push("--data-raw".to_string());
            parts.push(shell_quote(&http.body.text));
        }
        BodyKind::Form => {
            let mut any = false;
            for row in &http.body.form {
                if !row.enabled {
                    continue;
                }
                if let Some(fragment) = form_row_template(row) {
                    if row.name.is_empty() && row.has_equals.unwrap_or(true) {
                        warnings.push(issue(
                            "CURL_EXPORT_FORM",
                            "http.body.form",
                            "表单行名称为空且含等号；--data-urlencode 再导入时会省略前导等号，无法完全无损",
                            Some("请为表单行填写名称，或改用 raw 正文".to_string()),
                            Some(row.id.as_str()),
                        ));
                    }
                    any = true;
                    parts.push("--data-urlencode".to_string());
                    parts.push(shell_quote(&fragment));
                }
            }
            if !any {
                parts.push("--data-urlencode".to_string());
                parts.push("''".to_string());
            }
        }
    }

    // 高级选项
    parts.extend(render_options_parts(
        http.options.insecure,
        match http.options.follow_redirects {
            Some(true) => Some(RedirectMode::Follow),
            Some(false) => Some(RedirectMode::Manual),
            None => None,
        },
        http.options.timeout_ms,
        Some(http.options.proxy.as_str()),
        Some(http.options.proxy_authorization.as_str()),
        &mut warnings,
    ));

    parts.push("--".to_string());
    parts.push(shell_quote(&template_url_of_http(http)));
    (parts.join(" "), warnings)
}

/// 保留变量占位符的模板 cURL（只含启用项）；`rawCurl` 永不因导出改变。
pub fn template_curl_of_http(http: &HttpDraft) -> String {
    render_template_curl(http).0
}

// ---------------------------------------------------------------------------
// cURL 导入：Bash / Windows CMD 预处理与 token 捕获
// ---------------------------------------------------------------------------

/// 判断一段 cURL 文本是不是 Windows CMD 形式：CMD 续行 `^\r?\n`、脱字符转义引号 `^"`，
/// 或单行里对 cmd 元字符/JSON 花括号的脱字符转义（`^&`、`^{`、`^}` 等）。
/// Bash 单引号里的 `^&` 等不算 CMD；不含任何脱字符转义的普通 Bash 命令不受影响。
fn looks_like_cmd_input(input: &str) -> bool {
    if input.contains("^\n") || input.contains("^\r\n") || input.contains("^\"") {
        return true;
    }
    if input.contains('\'') {
        return false;
    }
    let chars: Vec<char> = input.chars().collect();
    chars.windows(2).any(|pair| {
        pair[0] == '^'
            && matches!(
                pair[1],
                '&' | '|' | '<' | '>' | '(' | ')' | '^' | '{' | '}' | '%' | '!'
            )
    })
}

/// 模拟 cmd.exe 对一行的处理：`^` 在引号外转义下一个字符（`^"`→`"`、`^&`→`&`、
/// `^{`→`{`），`^\r?\n` 是续行；`^\n\n`（Chrome 表示正文里的字面换行）经一次续行后
/// 第二个换行原样保留。引号内的 `^` 是字面量。这里只做词法处理，不执行任何命令。
fn strip_cmd_carets(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut index = 0usize;
    let mut in_quotes = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            in_quotes = !in_quotes;
            out.push(ch);
            index += 1;
            continue;
        }
        if ch == '^' && !in_quotes {
            match chars.get(index + 1) {
                None => {
                    index += 1;
                }
                Some('\r') if chars.get(index + 2) == Some(&'\n') => {
                    index += 3;
                }
                Some('\n') => {
                    index += 2;
                }
                Some(next) => {
                    out.push(*next);
                    index += 2;
                }
            }
            continue;
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// 把 cmd.exe 处理后的命令行按 MSVC C 运行时规则切成 argv（curl.exe 看到的就是这些 token）：
/// 空格/制表符分隔参数；双引号分组；引号内 `""` 是字面量 `"`；`\"` 按反斜杠计数规则处理。
/// 换行不当作分隔符（Chrome cmd 导出用 `^\n\n` 保留正文里的换行）。
fn tokenize_cmd_line(input: &str) -> Result<Vec<String>, String> {
    let line = strip_cmd_carets(input);
    let chars: Vec<char> = line.chars().collect();
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut in_quotes = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            // 只有连续反斜杠后面紧跟 `"` 时才有特殊含义：2n 个 → n 个反斜杠并切换引号；
            // 2n+1 个 → n 个反斜杠 + 字面量 `"`。
            let start = index;
            while index < chars.len() && chars[index] == '\\' {
                index += 1;
            }
            let count = index - start;
            if index < chars.len() && chars[index] == '"' {
                current.push_str(&"\\".repeat(count / 2));
                started = true;
                if count % 2 == 1 {
                    current.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
                index += 1;
            } else {
                current.push_str(&"\\".repeat(count));
                started = true;
            }
            continue;
        }
        if in_quotes {
            if ch == '"' {
                if chars.get(index + 1) == Some(&'"') {
                    // 引号内 `""` 表示字面量 `"`：Chrome cmd 导出把内部引号写成 `^"^"`。
                    current.push('"');
                    started = true;
                    index += 2;
                    continue;
                }
                in_quotes = false;
                index += 1;
                continue;
            }
            current.push(ch);
            started = true;
            index += 1;
            continue;
        }
        if ch == '"' {
            in_quotes = true;
            started = true;
            index += 1;
            continue;
        }
        if ch == ' ' || ch == '\t' {
            if started {
                tokens.push(std::mem::take(&mut current));
                started = false;
            }
            index += 1;
            continue;
        }
        current.push(ch);
        started = true;
        index += 1;
    }
    if in_quotes {
        return Err("curl 命令中存在未闭合的引号".to_string());
    }
    if started {
        tokens.push(current);
    }
    Ok(tokens)
}

/// 把粘贴的 cURL 文本归一化为 Bash tokenizer 也可读的形式：Bash 续行 `\\\r?\n` 由 tokenizer
/// 自己处理；CMD 形式先按 cmd.exe + MSVC argv 规则切成 token，再逐个用 Bash 单引号重新引用。
/// 不做任何 shell 展开、命令执行、文件读取或环境变量替换。
pub fn normalize_curl_input(input: &str) -> String {
    let trimmed = input.trim();
    if !looks_like_cmd_input(trimmed) {
        return trimmed.to_string();
    }
    match tokenize_cmd_line(trimmed) {
        Ok(tokens) => tokens
            .iter()
            .map(|token| shell_quote(token))
            .collect::<Vec<String>>()
            .join(" "),
        // token 化失败（如未闭合引号）时退回只剥脱字符，让 Bash tokenizer 报出同类错误。
        Err(_) => strip_cmd_carets(trimmed),
    }
}

fn best_effort_url(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut best: Option<usize> = None;
    for prefix in ["http://", "https://"] {
        if let Some(found) = lower.find(prefix) {
            best = Some(best.map_or(found, |current| current.min(found)));
        }
    }
    let Some(start) = best else {
        return String::new();
    };
    let rest = &input[start..];
    let end = rest
        .find(|ch: char| {
            ch.is_whitespace() || matches!(ch, '\'' | '"' | '\\' | '^' | '`' | ')' | ',')
        })
        .unwrap_or(rest.len());
    rest[..end].trim().to_string()
}

/// 被拒绝的参数若后面跟着一个像取值的 token（如 `-F 'a=b'`、`-T upload.bin`），
/// 捕获器仍把它当作该参数的取值跳过，避免误当成 URL 或正文。
fn looks_like_rejected_value(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    !token.starts_with('-')
        && !lower.starts_with("http://")
        && !lower.starts_with("https://")
        && token != "curl"
}

/// 把模板里的 `{{...}}` 占位符替换为指定文本，用于旧解析器对模板 cURL 的“可解析性探针”。
fn mask_placeholders(input: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut index = 0usize;
    while index < input.len() {
        let rest = &input[index..];
        if rest.starts_with("{{") {
            if let Some(offset) = rest[2..].find("}}") {
                out.push_str(replacement);
                index += 2 + offset + 2;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or('\0');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

#[derive(Debug, Default)]
struct Ids {
    q: usize,
    h: usize,
    c: usize,
    f: usize,
}

impl Ids {
    fn new() -> Self {
        Self {
            q: 1,
            h: 1,
            c: 1,
            f: 1,
        }
    }

    fn next_q(&mut self) -> String {
        let id = format!("q{}", self.q);
        self.q += 1;
        id
    }

    fn next_h(&mut self) -> String {
        let id = format!("h{}", self.h);
        self.h += 1;
        id
    }

    fn next_c(&mut self) -> String {
        let id = format!("c{}", self.c);
        self.c += 1;
        id
    }

    fn next_f(&mut self) -> String {
        let id = format!("f{}", self.f);
        self.f += 1;
        id
    }
}

#[derive(Debug, Clone)]
enum DataPart {
    Raw { text: String },
    UrlEncoded { name: String, value: String, has_equals: bool },
}

fn data_part_old_text(part: &DataPart) -> String {
    match part {
        DataPart::Raw { text } => text.clone(),
        DataPart::UrlEncoded {
            name,
            value,
            has_equals,
        } => {
            if *has_equals && !name.is_empty() {
                format!("{}={}", name, encode_uri_component(value))
            } else {
                encode_uri_component(value)
            }
        }
    }
}

/// 旧解析器语义下多个 data 片段以 `&` 拼接后的正文文本。
fn data_parts_text(parts: &[DataPart]) -> String {
    parts
        .iter()
        .map(data_part_old_text)
        .collect::<Vec<String>>()
        .join("&")
}

#[derive(Debug, Clone)]
enum HeaderEvent {
    Explicit { entry: HeaderEntry, raw: String },
    Convenience {
        name: &'static str,
        value: String,
        source: &'static str,
    },
}

#[derive(Debug)]
struct CurlCapture {
    url: Option<String>,
    base_query_rows: Vec<KeyValueRow>,
    url_query_rows: Vec<KeyValueRow>,
    method: Option<String>,
    get_mode: bool,
    json_mode: bool,
    insecure: Option<bool>,
    redirect: Option<RedirectMode>,
    max_time_ms: Option<i64>,
    connect_timeout_ms: Option<i64>,
    proxy: Option<String>,
    proxy_authorization: Option<String>,
    proxy_user: Option<String>,
    noproxy_all: bool,
    header_events: Vec<HeaderEvent>,
    explicit_names: HashSet<String>,
    convenience_params: Vec<(String, usize)>,
    auth_events: Vec<(usize, AuthDraft)>,
    cookie_rows: Vec<KeyValueRow>,
    data_parts: Vec<DataPart>,
    has_data: bool,
    params: Vec<CurlParamInfo>,
    errors: Vec<FieldIssue>,
    ids: Ids,
}

impl CurlCapture {
    fn new() -> Self {
        Self {
            url: None,
            base_query_rows: Vec::new(),
            url_query_rows: Vec::new(),
            method: None,
            get_mode: false,
            json_mode: false,
            insecure: None,
            redirect: None,
            max_time_ms: None,
            connect_timeout_ms: None,
            proxy: None,
            proxy_authorization: None,
            proxy_user: None,
            noproxy_all: false,
            header_events: Vec::new(),
            explicit_names: HashSet::new(),
            convenience_params: Vec::new(),
            auth_events: Vec::new(),
            cookie_rows: Vec::new(),
            data_parts: Vec::new(),
            has_data: false,
            params: Vec::new(),
            errors: Vec::new(),
            ids: Ids::new(),
        }
    }

    fn param(&mut self, flag: &str, kind: CurlParamKind, detail: impl Into<String>) -> usize {
        self.params.push(CurlParamInfo {
            flag: flag.to_string(),
            kind,
            detail: detail.into(),
        });
        self.params.len() - 1
    }

    fn error(&mut self, code: &str, message: impl Into<String>) {
        self.errors
            .push(issue(code, "curl", message, None, None));
    }

    fn add_positional_url(&mut self, token: &str) {
        let pi = self.param("URL", CurlParamKind::Applied, String::new());
        if self.url.is_some() {
            self.params[pi].kind = CurlParamKind::Rejected;
            self.params[pi].detail = "只支持一个目标 URL".to_string();
            self.error("CURL_MULTIPLE_URL", MULTIPLE_URL_ERROR);
            return;
        }
        let (base, rows, next) = split_url_query(token);
        self.url = Some(base);
        self.base_query_rows = rows;
        self.ids.q = self.ids.q.max(next);
        self.params[pi].detail = format!("目标 URL: {token}");
    }

    fn handle_header(&mut self, value: &str, pi: usize) {
        match parse_header_line(value) {
            Ok(entry) => {
                let key = entry.name.to_lowercase();
                self.explicit_names.insert(key);
                self.params[pi].detail = format!("请求头: {}", entry.name);
                self.header_events.push(HeaderEvent::Explicit {
                    entry,
                    raw: value.to_string(),
                });
            }
            Err(error) => {
                self.params[pi].kind = CurlParamKind::Rejected;
                self.params[pi].detail = "Header 格式无效".to_string();
                self.error("CURL_INVALID_HEADER", error.0);
            }
        }
    }

    fn handle_convenience(
        &mut self,
        name: &'static str,
        value: &str,
        source: &'static str,
        pi: usize,
    ) {
        self.header_events.push(HeaderEvent::Convenience {
            name,
            value: value.to_string(),
            source,
        });
        self.convenience_params.push((name.to_lowercase(), pi));
        self.params[pi].detail = format!("便捷请求头: {name}");
    }

    fn handle_cookie(&mut self, value: &str, pi: usize) {
        let cookie = value.trim();
        if cookie.is_empty() {
            self.params[pi].kind = CurlParamKind::Ignored;
            self.params[pi].detail = "空 Cookie 值，已忽略".to_string();
            return;
        }
        if !cookie.contains('=') {
            self.params[pi].kind = CurlParamKind::Rejected;
            self.params[pi].detail = "疑似 Cookie 文件路径，不支持读取文件".to_string();
            self.error(
                "CURL_COOKIE_FILE",
                "不支持从文件读取 cookie；-b/--cookie 请直接传入 name=value 形式的 cookie 内容",
            );
            return;
        }
        for piece in cookie.split(';') {
            let piece = piece.trim();
            if piece.is_empty() {
                continue;
            }
            let (name, value, has_equals) = match piece.find('=') {
                Some(index) => (
                    piece[..index].to_string(),
                    piece[index + 1..].to_string(),
                    true,
                ),
                None => (piece.to_string(), String::new(), false),
            };
            let id = self.ids.next_c();
            self.cookie_rows.push(KeyValueRow {
                id,
                name,
                value,
                enabled: true,
                raw: Some(piece.to_string()),
                has_equals: Some(has_equals),
                source: Some("curl:cookie".to_string()),
            });
        }
        self.params[pi].detail = format!("Cookie: {cookie}");
    }

    fn handle_data_urlencode(&mut self, value: &str, pi: usize) {
        let at_before_equals = match value.find('=') {
            Some(index) => value[..index].contains('@'),
            None => value.contains('@'),
        };
        if value.starts_with('@') || at_before_equals {
            self.params[pi].kind = CurlParamKind::Rejected;
            self.params[pi].detail = "不支持从文件读取 --data-urlencode 内容".to_string();
            self.error(
                "CURL_FILE_REFERENCE",
                "不支持从文件读取 --data-urlencode 内容",
            );
            return;
        }
        let (name, data_value, has_equals) = match value.find('=') {
            Some(index) if index > 0 => (
                value[..index].to_string(),
                value[index + 1..].to_string(),
                true,
            ),
            Some(_) => (String::new(), value[1..].to_string(), false),
            None => (String::new(), value.to_string(), false),
        };
        self.params[pi].detail = if has_equals {
            format!("表单字段: {name}")
        } else {
            "表单字段".to_string()
        };
        self.data_parts.push(DataPart::UrlEncoded {
            name,
            value: data_value,
            has_equals,
        });
        self.has_data = true;
    }

    fn handle_url_query(&mut self, value: &str, pi: usize) {
        if value.starts_with('@') || value.starts_with("+@") {
            self.params[pi].kind = CurlParamKind::Rejected;
            self.params[pi].detail = "不支持从文件读取 --url-query 内容".to_string();
            self.error("CURL_FILE_REFERENCE", "不支持从文件读取 --url-query 内容");
            return;
        }
        self.params[pi].detail = format!("Query: {value}");
        if let Some(rest) = value.strip_prefix('+') {
            let (name, data_value, has_equals) = match rest.find('=') {
                Some(index) if index > 0 => (
                    rest[..index].to_string(),
                    rest[index + 1..].to_string(),
                    true,
                ),
                Some(_) => (String::new(), rest[1..].to_string(), false),
                None => (String::new(), rest.to_string(), false),
            };
            let id = self.ids.next_q();
            self.url_query_rows.push(KeyValueRow {
                id,
                name,
                value: data_value,
                enabled: true,
                raw: None,
                has_equals: Some(has_equals),
                source: Some("curl:url-query".to_string()),
            });
        } else {
            for fragment in value.split('&') {
                let id = self.ids.next_q();
                self.url_query_rows.push(query_row_from_fragment(
                    fragment,
                    "curl:url-query",
                    id,
                ));
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn apply_mapped(&mut self, flag: &str, value: &str, pi: usize) {
        match flag {
            "-X" | "--request" => {
                self.method = Some(value.to_string());
                self.params[pi].detail = format!("请求方法: {value}");
            }
            "-H" | "--header" => self.handle_header(value, pi),
            "-b" | "--cookie" => self.handle_cookie(value, pi),
            "-A" | "--user-agent" => self.handle_convenience("User-Agent", value, "curl:-A", pi),
            "-e" | "--referer" => self.handle_convenience("Referer", value, "curl:-e", pi),
            "-u" | "--user" => {
                let (username, password) = match value.find(':') {
                    Some(index) => (value[..index].to_string(), value[index + 1..].to_string()),
                    None => (value.to_string(), String::new()),
                };
                let draft = AuthDraft {
                    kind: AuthKind::Basic,
                    username,
                    password,
                    ..AuthDraft::default()
                };
                self.params[pi].detail = "Basic 认证".to_string();
                self.auth_events.push((pi, draft));
            }
            "--oauth2-bearer" => {
                let draft = AuthDraft {
                    kind: AuthKind::Bearer,
                    token: value.to_string(),
                    ..AuthDraft::default()
                };
                self.params[pi].detail = "Bearer 认证".to_string();
                self.auth_events.push((pi, draft));
            }
            "-U" | "--proxy-user" => {
                self.proxy_user = Some(value.to_string());
                self.params[pi].detail = "代理认证".to_string();
            }
            "-x" | "--proxy" => match validate_proxy(value) {
                Ok(validated) => {
                    self.proxy = Some(validated.url.clone());
                    self.proxy_authorization = validated.authorization;
                    self.params[pi].detail = format!("代理: {}", validated.url);
                }
                Err(error) => {
                    self.params[pi].kind = CurlParamKind::Rejected;
                    self.params[pi].detail = "代理地址无效".to_string();
                    self.error("CURL_INVALID_PROXY", error.0);
                }
            },
            "--noproxy" => {
                if value.trim() == "*" {
                    self.noproxy_all = true;
                    self.params[pi].detail = "强制直连（--noproxy *）".to_string();
                } else {
                    self.params[pi].kind = CurlParamKind::Rejected;
                    self.params[pi].detail = "仅支持 --noproxy *".to_string();
                    self.error(
                        "CURL_UNSUPPORTED_NOPROXY",
                        "暂不支持按主机列表绕过代理；--noproxy 目前仅支持 *（强制直连）",
                    );
                }
            }
            "-r" | "--range" => self.handle_convenience("Range", value, "curl:-r", pi),
            "-m" | "--max-time" => match parse_seconds(value, flag) {
                Ok(milliseconds) => {
                    self.max_time_ms = Some(milliseconds);
                    self.params[pi].detail = format!("超时: {milliseconds} ms");
                }
                Err(error) => {
                    self.params[pi].kind = CurlParamKind::Rejected;
                    self.params[pi].detail = "超时取值无效".to_string();
                    self.error("CURL_INVALID_TIMEOUT", error.0);
                }
            },
            "--connect-timeout" => match parse_seconds(value, flag) {
                Ok(milliseconds) => {
                    self.connect_timeout_ms = Some(milliseconds);
                    self.params[pi].detail =
                        format!("连接超时（作为请求超时）: {milliseconds} ms");
                }
                Err(error) => {
                    self.params[pi].kind = CurlParamKind::Rejected;
                    self.params[pi].detail = "超时取值无效".to_string();
                    self.error("CURL_INVALID_TIMEOUT", error.0);
                }
            },
            "--data-urlencode" => self.handle_data_urlencode(value, pi),
            "--json" => {
                if value.starts_with('@') {
                    self.params[pi].kind = CurlParamKind::Rejected;
                    self.params[pi].detail = "不支持从文件读取 --json 内容".to_string();
                    self.error("CURL_FILE_REFERENCE", "不支持从文件读取 --json 内容");
                } else {
                    self.data_parts.push(DataPart::Raw {
                        text: value.to_string(),
                    });
                    self.has_data = true;
                    self.json_mode = true;
                    self.params[pi].detail = "JSON 请求体".to_string();
                }
            }
            "--url-query" => self.handle_url_query(value, pi),
            "--proto" | "--proto-redir" | "--proto-default" => {
                match validate_protocol_list(flag, value) {
                    Ok(()) => {
                        self.params[pi].detail = format!("协议白名单: {value}");
                    }
                    Err(error) => {
                        self.params[pi].kind = CurlParamKind::Rejected;
                        self.params[pi].detail = "协议限制无效".to_string();
                        self.error("CURL_INVALID_PROTOCOL", error.0);
                    }
                }
            }
            "--url" => {
                if self.url.is_some() {
                    self.params[pi].kind = CurlParamKind::Rejected;
                    self.params[pi].detail = "只支持一个目标 URL".to_string();
                    self.error("CURL_MULTIPLE_URL", MULTIPLE_URL_ERROR);
                } else {
                    let (base, rows, next) = split_url_query(value);
                    self.url = Some(base);
                    self.base_query_rows = rows;
                    self.ids.q = self.ids.q.max(next);
                    self.params[pi].detail = format!("目标 URL: {value}");
                }
            }
            "--data-raw" => {
                self.data_parts.push(DataPart::Raw {
                    text: value.to_string(),
                });
                self.has_data = true;
                self.params[pi].detail = "请求体（raw）".to_string();
            }
            "-d" | "--data" | "--data-binary" | "--data-ascii" => {
                if value.starts_with('@') {
                    self.params[pi].kind = CurlParamKind::Rejected;
                    self.params[pi].detail = "不支持从文件读取请求体".to_string();
                    self.error(
                        "CURL_FILE_REFERENCE",
                        "不支持从文件读取请求体（以 @ 开头），请直接粘贴内容",
                    );
                } else {
                    self.data_parts.push(DataPart::Raw {
                        text: value.to_string(),
                    });
                    self.has_data = true;
                    self.params[pi].detail = "请求体（raw）".to_string();
                }
            }
            _ => {
                self.params[pi].kind = CurlParamKind::Rejected;
                self.params[pi].detail = "不支持的 curl 参数".to_string();
                self.error("CURL_UNSUPPORTED_PARAM", format!("不支持的 curl 参数: {flag}"));
            }
        }
    }

    fn run(mut self, tokens: &[String], raw_input: &str) -> (HttpDraft, Vec<CurlParamInfo>, Vec<FieldIssue>, Vec<FieldIssue>) {
        let mut index = 0usize;
        if tokens.first().map(String::as_str) == Some("curl") {
            index = 1;
        }
        let mut end_of_options = false;
        while index < tokens.len() {
            let token = tokens[index].clone();

            if end_of_options {
                self.add_positional_url(&token);
                index += 1;
                continue;
            }
            if token == "--" {
                end_of_options = true;
                index += 1;
                continue;
            }

            if let Some(stripped) = token.strip_prefix("--") {
                let (name, inline) = match stripped.find('=') {
                    Some(equals) => (
                        &stripped[..equals],
                        Some(stripped[equals + 1..].to_string()),
                    ),
                    None => (stripped, None),
                };
                let flag = format!("--{name}");
                if matches!(
                    name,
                    "head"
                        | "get"
                        | "insecure"
                        | "no-insecure"
                        | "location"
                        | "location-trusted"
                        | "follow"
                        | "no-location"
                ) {
                    let pi = self.param(&flag, CurlParamKind::Applied, String::new());
                    if inline.is_some() {
                        self.params[pi].kind = CurlParamKind::Rejected;
                        self.params[pi].detail = "不接受取值".to_string();
                        self.error(
                            "CURL_UNEXPECTED_VALUE",
                            format!("参数 --{name} 不接受取值"),
                        );
                    } else {
                        match name {
                            "head" => {
                                self.method = Some("HEAD".to_string());
                                self.params[pi].detail = "请求方法: HEAD".to_string();
                            }
                            "get" => {
                                self.get_mode = true;
                                self.params[pi].detail = "把请求体数据放入 Query".to_string();
                            }
                            "insecure" => {
                                self.insecure = Some(true);
                                self.params[pi].detail = "跳过 TLS 证书校验".to_string();
                            }
                            "no-insecure" => {
                                self.insecure = Some(false);
                                self.params[pi].detail = "启用 TLS 证书校验（显式）".to_string();
                            }
                            "location" | "location-trusted" | "follow" => {
                                self.redirect = Some(RedirectMode::Follow);
                                self.params[pi].detail = "跟随重定向".to_string();
                            }
                            "no-location" => {
                                self.redirect = Some(RedirectMode::Manual);
                                self.params[pi].detail = "不跟随重定向（显式）".to_string();
                            }
                            _ => {}
                        }
                    }
                    index += 1;
                    continue;
                }
                match classify_long_option(name) {
                    None => {
                        self.param(&flag, CurlParamKind::Rejected, "不支持的 curl 参数");
                        self.error(
                            "CURL_UNSUPPORTED_PARAM",
                            format!("不支持的 curl 参数: --{name}"),
                        );
                    }
                    Some(ParamClass::Rejected) => {
                        let detail = reject_message(&flag).unwrap_or("不支持的 curl 参数");
                        self.param(&flag, CurlParamKind::Rejected, detail);
                        self.error("CURL_UNSUPPORTED_PARAM", reject_flag(&flag).0);
                        if inline.is_none()
                            && tokens
                                .get(index + 1)
                                .map(|next| looks_like_rejected_value(next))
                                .unwrap_or(false)
                        {
                            index += 1;
                        }
                    }
                    Some(ParamClass::Ignored) => {
                        let takes = long_option_takes_value(name);
                        let pi = self.param(
                            &flag,
                            CurlParamKind::Ignored,
                            "仅影响 curl 本地行为，已忽略",
                        );
                        if takes && inline.is_none() {
                            if tokens.get(index + 1).is_some() {
                                index += 1;
                            } else {
                                self.params[pi].kind = CurlParamKind::Rejected;
                                self.params[pi].detail = "缺少取值".to_string();
                                self.error(
                                    "CURL_MISSING_VALUE",
                                    format!("参数 --{name} 缺少取值"),
                                );
                            }
                        } else if !takes && inline.is_some() {
                            self.params[pi].kind = CurlParamKind::Rejected;
                            self.params[pi].detail = "不接受取值".to_string();
                            self.error(
                                "CURL_UNEXPECTED_VALUE",
                                format!("参数 --{name} 不接受取值"),
                            );
                        }
                    }
                    Some(ParamClass::Applied) => {
                        let takes = long_option_takes_value(name);
                        let value = if let Some(inline_value) = inline {
                            inline_value
                        } else if takes {
                            match tokens.get(index + 1) {
                                Some(next) => {
                                    index += 1;
                                    next.clone()
                                }
                                None => {
                                    self.param(
                                        &flag,
                                        CurlParamKind::Rejected,
                                        "缺少取值",
                                    );
                                    self.error(
                                        "CURL_MISSING_VALUE",
                                        format!("参数 --{name} 缺少取值"),
                                    );
                                    index += 1;
                                    continue;
                                }
                            }
                        } else {
                            String::new()
                        };
                        let pi = self.param(&flag, CurlParamKind::Applied, String::new());
                        self.apply_mapped(&flag, &value, pi);
                    }
                }
                index += 1;
                continue;
            }

            if token.starts_with('-') && token != "-" {
                let chars: Vec<char> = token.chars().collect();
                let mut cursor = 1usize;
                while cursor < chars.len() {
                    let flag = chars[cursor];
                    let flag_text = format!("-{flag}");
                    match classify_short_option(flag) {
                        None => {
                            self.param(&flag_text, CurlParamKind::Rejected, "不支持的 curl 参数");
                            self.error(
                                "CURL_UNSUPPORTED_PARAM",
                                format!("不支持的 curl 参数: {flag_text}"),
                            );
                            break;
                        }
                        Some(ParamClass::Rejected) => {
                            let detail = reject_message(&flag_text).unwrap_or("不支持的 curl 参数");
                            self.param(&flag_text, CurlParamKind::Rejected, detail);
                            self.error("CURL_UNSUPPORTED_PARAM", reject_flag(&flag_text).0);
                            let attached: String = chars[cursor + 1..].iter().collect();
                            if attached.is_empty()
                                && tokens
                                    .get(index + 1)
                                    .map(|next| looks_like_rejected_value(next))
                                    .unwrap_or(false)
                            {
                                index += 1;
                            }
                            break;
                        }
                        Some(ParamClass::Ignored) => {
                            let takes = short_option_takes_value(flag);
                            let pi = self.param(
                                &flag_text,
                                CurlParamKind::Ignored,
                                "仅影响 curl 本地行为，已忽略",
                            );
                            if takes {
                                let attached: String = chars[cursor + 1..].iter().collect();
                                if attached.is_empty() {
                                    if tokens.get(index + 1).is_some() {
                                        index += 1;
                                    } else {
                                        self.params[pi].kind = CurlParamKind::Rejected;
                                        self.params[pi].detail = "缺少取值".to_string();
                                        self.error(
                                            "CURL_MISSING_VALUE",
                                            format!("参数 {flag_text} 缺少取值"),
                                        );
                                    }
                                }
                                break;
                            }
                            cursor += 1;
                            continue;
                        }
                        Some(ParamClass::Applied) => {
                            if matches!(flag, 'I' | 'G' | 'k' | 'L') {
                                let pi =
                                    self.param(&flag_text, CurlParamKind::Applied, String::new());
                                match flag {
                                    'I' => {
                                        self.method = Some("HEAD".to_string());
                                        self.params[pi].detail = "请求方法: HEAD".to_string();
                                    }
                                    'G' => {
                                        self.get_mode = true;
                                        self.params[pi].detail =
                                            "把请求体数据放入 Query".to_string();
                                    }
                                    'k' => {
                                        self.insecure = Some(true);
                                        self.params[pi].detail =
                                            "跳过 TLS 证书校验".to_string();
                                    }
                                    'L' => {
                                        self.redirect = Some(RedirectMode::Follow);
                                        self.params[pi].detail = "跟随重定向".to_string();
                                    }
                                    _ => {}
                                }
                                cursor += 1;
                                continue;
                            }
                            let attached: String = chars[cursor + 1..].iter().collect();
                            let value = if attached.is_empty() {
                                match tokens.get(index + 1) {
                                    Some(next) => {
                                        index += 1;
                                        next.clone()
                                    }
                                    None => {
                                        self.param(&flag_text, CurlParamKind::Rejected, "缺少取值");
                                        self.error(
                                            "CURL_MISSING_VALUE",
                                            format!("参数 {flag_text} 缺少取值"),
                                        );
                                        break;
                                    }
                                }
                            } else {
                                attached
                            };
                            let pi = self.param(&flag_text, CurlParamKind::Applied, String::new());
                            self.apply_mapped(&flag_text, &value, pi);
                            break;
                        }
                    }
                }
                index += 1;
                continue;
            }

            self.add_positional_url(&token);
            index += 1;
        }

        self.finish(raw_input)
    }

    fn finish(
        mut self,
        raw_input: &str,
    ) -> (HttpDraft, Vec<CurlParamInfo>, Vec<FieldIssue>, Vec<FieldIssue>) {
        let warnings: Vec<FieldIssue> = Vec::new();

        // 便捷头 / 认证参数的最终状态（被显式头或后续参数覆盖的标为 ignored）
        let explicit = self.explicit_names.clone();
        let convenience = self.convenience_params.clone();
        for (position, (key, param_index)) in convenience.iter().enumerate() {
            let later_same = convenience[position + 1..]
                .iter()
                .any(|(other, _)| other == key);
            if let Some(param) = self.params.get_mut(*param_index) {
                if explicit.contains(key) {
                    param.kind = CurlParamKind::Ignored;
                    param.detail = format!("已被显式 {key} 请求头覆盖");
                } else if later_same {
                    param.kind = CurlParamKind::Ignored;
                    param.detail = "被后续同名便捷参数覆盖".to_string();
                }
            }
        }
        let explicit_auth = explicit.contains("authorization");
        let auth_count = self.auth_events.len();
        for (position, (param_index, _)) in self.auth_events.iter().enumerate() {
            if let Some(param) = self.params.get_mut(*param_index) {
                if explicit_auth {
                    param.kind = CurlParamKind::Ignored;
                    param.detail = "已被显式 Authorization 请求头覆盖".to_string();
                } else if position + 1 < auth_count {
                    param.kind = CurlParamKind::Ignored;
                    param.detail = "被后续认证参数覆盖".to_string();
                }
            }
        }
        let auth = self
            .auth_events
            .last()
            .map(|(_, draft)| draft.clone())
            .unwrap_or_default();

        // 方法
        let method = match &self.method {
            Some(raw) => match validate_method(raw) {
                Ok(method) => method,
                Err(error) => {
                    self.errors.push(issue(
                        "CURL_INVALID_METHOD",
                        "curl",
                        error.0,
                        None,
                        None,
                    ));
                    let upper = raw.trim().to_uppercase();
                    if upper.is_empty() {
                        "GET".to_string()
                    } else {
                        upper
                    }
                }
            },
            None => {
                if self.get_mode || !self.has_data {
                    "GET".to_string()
                } else {
                    "POST".to_string()
                }
            }
        };
        if self.url.is_none() {
            self.errors
                .push(issue("CURL_NO_URL", "curl", "未找到 URL", None, None));
        }

        // Header 行（显式 + 未被显式同名头覆盖的便捷头），保持 token 顺序
        let mut header_rows: Vec<KeyValueRow> = Vec::new();
        for event in self.header_events.clone() {
            match event {
                HeaderEvent::Explicit { entry, raw } => {
                    let id = self.ids.next_h();
                    header_rows.push(KeyValueRow {
                        id,
                        name: entry.name,
                        value: entry.value,
                        enabled: true,
                        raw: Some(raw),
                        has_equals: None,
                        source: Some("curl".to_string()),
                    });
                }
                HeaderEvent::Convenience {
                    name,
                    value,
                    source,
                } => {
                    if self.explicit_names.contains(&name.to_lowercase()) {
                        continue;
                    }
                    let id = self.ids.next_h();
                    header_rows.push(KeyValueRow {
                        id,
                        name: name.to_string(),
                        value,
                        enabled: true,
                        raw: None,
                        has_equals: None,
                        source: Some(source.to_string()),
                    });
                }
            }
        }

        // Query 行：URL 原始查询 + --url-query + (-G 时的 data)
        let mut query_rows: Vec<KeyValueRow> = self.base_query_rows.clone();
        query_rows.extend(self.url_query_rows.iter().cloned());

        // 请求体 / -G 的查询数据
        let mut body = BodyDraft::default();
        let mut get_query_rows: Vec<KeyValueRow> = Vec::new();
        if self.get_mode {
            if self.json_mode {
                self.errors.push(issue(
                    "CURL_GET_JSON",
                    "curl",
                    "暂不支持 -G/--get 与 --json 组合",
                    None,
                    None,
                ));
            }
            let joined = data_parts_text(&self.data_parts);
            if !joined.is_empty() {
                for part in &self.data_parts {
                    match part {
                        DataPart::Raw { text } => {
                            for fragment in text.split('&') {
                                let id = self.ids.next_q();
                                get_query_rows.push(query_row_from_fragment(
                                    fragment,
                                    "curl:get-data",
                                    id,
                                ));
                            }
                        }
                        DataPart::UrlEncoded {
                            name,
                            value,
                            has_equals,
                        } => {
                            let id = self.ids.next_q();
                            if name.is_empty() && value.is_empty() && !*has_equals {
                                get_query_rows.push(KeyValueRow {
                                    id,
                                    name: String::new(),
                                    value: String::new(),
                                    enabled: true,
                                    raw: Some(String::new()),
                                    has_equals: None,
                                    source: Some("curl:get-data".to_string()),
                                });
                            } else {
                                get_query_rows.push(KeyValueRow {
                                    id,
                                    name: name.clone(),
                                    value: value.clone(),
                                    enabled: true,
                                    raw: None,
                                    has_equals: Some(*has_equals),
                                    source: Some("curl:get-data".to_string()),
                                });
                            }
                        }
                    }
                }
            }
        } else if self.has_data {
            if self.json_mode {
                body.kind = BodyKind::Json;
                body.text = data_parts_text(&self.data_parts);
            } else if !self.data_parts.is_empty()
                && self
                    .data_parts
                    .iter()
                    .all(|part| matches!(part, DataPart::UrlEncoded { .. }))
            {
                body.kind = BodyKind::Form;
                for part in &self.data_parts {
                    if let DataPart::UrlEncoded {
                        name,
                        value,
                        has_equals,
                    } = part
                    {
                        let id = self.ids.next_f();
                        body.form.push(KeyValueRow {
                            id,
                            name: name.clone(),
                            value: value.clone(),
                            enabled: true,
                            raw: None,
                            has_equals: Some(*has_equals),
                            source: Some("curl:data-urlencode".to_string()),
                        });
                    }
                }
            } else {
                let text = data_parts_text(&self.data_parts);
                // 合法的 JSON 正文按 JSON 草稿保存，便于树形编辑与类型化变量；预览仍保持旧语义。
                // 模板正文（字符串外含 {{变量}}）本身不是合法 JSON，但若显式声明了 JSON
                // Content-Type，也按 JSON 草稿保存，保证模板 cURL 再导入后仍按 JSON 规则展开。
                let content_type_is_json = self.header_events.iter().any(|event| match event {
                    HeaderEvent::Explicit { entry, .. } => {
                        entry.name.eq_ignore_ascii_case("content-type")
                            && entry.value.to_ascii_lowercase().contains("json")
                    }
                    HeaderEvent::Convenience { .. } => false,
                });
                let valid_json = serde_json::from_str::<Json>(&text).is_ok();
                // JSON 形模板（字符串外含 {{变量}}）不能只靠 Content-Type 判定：显式
                // Content-Type 可能是 text/plain，或对应行被禁用/不在模板导出里；否则再导入
                // 会退化成 Raw，字符串变量不再加引号/转义，实际正文被静默改写。
                let json_template = json_template_looks_valid(&text);
                body.kind = if valid_json
                    || json_template
                    || (content_type_is_json && text.contains("{{"))
                {
                    BodyKind::Json
                } else {
                    BodyKind::Raw
                };
                body.text = text;
            }
        }
        query_rows.extend(get_query_rows);

        // 旧解析规则自动补充的 Header（仅当草稿以 JSON 正文表示旧 -d/--json 时才需要物化）
        if !self.get_mode && self.has_data {
            let explicit_ct = self.explicit_names.contains("content-type");
            if self.json_mode {
                if !explicit_ct {
                    let id = self.ids.next_h();
                    header_rows.push(KeyValueRow {
                        id,
                        name: "Content-Type".to_string(),
                        value: "application/json".to_string(),
                        enabled: true,
                        raw: None,
                        has_equals: None,
                        source: Some("curl:implicit".to_string()),
                    });
                }
                if !self.explicit_names.contains("accept") {
                    let id = self.ids.next_h();
                    header_rows.push(KeyValueRow {
                        id,
                        name: "Accept".to_string(),
                        value: "application/json".to_string(),
                        enabled: true,
                        raw: None,
                        has_equals: None,
                        source: Some("curl:implicit".to_string()),
                    });
                }
            } else if body.kind == BodyKind::Json && !explicit_ct {
                // 旧 -d 规则补的是表单 Content-Type；正文虽然是 JSON，也不能改成 application/json。
                let id = self.ids.next_h();
                header_rows.push(KeyValueRow {
                    id,
                    name: "Content-Type".to_string(),
                    value: "application/x-www-form-urlencoded".to_string(),
                    enabled: true,
                    raw: None,
                    has_equals: None,
                    source: Some("curl:implicit".to_string()),
                });
            }
        }

        let mut draft = HttpDraft {
            schema_version: 1,
            source: DraftSource::Curl,
            raw_curl: Some(raw_input.to_string()),
            editor_mode: EditorMode::Params,
            method,
            url: self.url.clone().unwrap_or_default(),
            query: query_rows,
            headers: header_rows,
            cookies: self.cookie_rows.clone(),
            auth,
            body,
            options: OptionsDraft::default(),
            variables: Vec::new(),
            environment_id: None,
        };

        let timeout_ms = self.max_time_ms.or(self.connect_timeout_ms);
        draft.options.timeout_ms = timeout_ms;
        draft.options.insecure = self.insecure;
        draft.options.follow_redirects = match self.redirect {
            Some(RedirectMode::Follow) => Some(true),
            Some(RedirectMode::Manual) => Some(false),
            None => None,
        };
        if self.noproxy_all {
            draft.options.proxy = "direct".to_string();
            draft.options.proxy_authorization = String::new();
        } else {
            if let Some(proxy_user) = &self.proxy_user {
                if self.proxy.is_none() {
                    self.errors.push(issue(
                        "CURL_PROXY_USER_WITHOUT_PROXY",
                        "curl",
                        "使用 -U/--proxy-user 时必须同时提供 -x/--proxy（环境代理暂不支持自定义代理认证）",
                        None,
                        None,
                    ));
                } else {
                    draft.options.proxy_authorization = basic_auth(proxy_user);
                }
            } else if let Some(authorization) = &self.proxy_authorization {
                draft.options.proxy_authorization = authorization.clone();
            }
            if let Some(proxy) = &self.proxy {
                draft.options.proxy = proxy.clone();
            }
        }

        (draft, self.params, warnings, self.errors)
    }
}

fn capture_curl(
    input: &str,
) -> (
    HttpDraft,
    Vec<CurlParamInfo>,
    Vec<FieldIssue>,
    Vec<FieldIssue>,
) {
    let normalized = normalize_curl_input(input);
    let tokens = match tokenize_curl(&normalized) {
        Ok(tokens) => tokens,
        Err(error) => {
            let mut draft = default_request_draft();
            draft.http.raw_curl = Some(input.to_string());
            draft.http.source = DraftSource::Curl;
            let best = best_effort_url(input);
            if !best.is_empty() {
                let (base, rows, next) = split_url_query(&best);
                draft.http.url = base;
                draft.http.query = rows;
                let _ = next;
            }
            let issue = issue(
                "CURL_TOKENIZE",
                "curl",
                error.0,
                Some("请检查引号是否闭合；Bash 续行用反斜杠，Windows CMD 续行用 ^".to_string()),
                None,
            );
            return (draft.http, Vec::new(), Vec::new(), vec![issue]);
        }
    };
    CurlCapture::new().run(&tokens, input)
}

/// 把原始 cURL 解析为可编辑草稿。失败时也返回尽量可用的草稿（method GET、url 尽量提取）与 errors，
/// 不 panic、不执行 shell、不读文件、不展开环境变量。
pub fn parse_curl_to_draft(input: &str) -> ParseDraftResult {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        let mut draft = default_request_draft();
        draft.http.raw_curl = Some(input.to_string());
        draft.http.source = DraftSource::Curl;
        return ParseDraftResult {
            draft,
            params: Vec::new(),
            warnings: Vec::new(),
            errors: vec![issue("CURL_EMPTY", "curl", "curl 命令为空", None, None)],
        };
    }
    let normalized = normalize_curl_input(input);
    let old_result = crate::curl_parser::parse_curl_command(&normalized);
    let (mut http, params, mut warnings, mut errors) = capture_curl(input);
    http.raw_curl = Some(input.to_string());
    http.source = DraftSource::Curl;
    if errors.is_empty() {
        if let Err(error) = &old_result {
            // 模板 cURL（URL 里含 {{变量}}）会被旧解析器判为 URL 无效；用占位值做一次探针，
            // 只要替换后能被旧解析器接受，就视为合法的模板导入（变量在 preview 阶段展开）。
            let mut template_ok = false;
            if input.contains("{{") {
                // 依次尝试：普通 token、整段 URL（{{base}}/x）、IPv6 主机位（[{{host}}]）。
                for replacement in ["placeholder", "http://placeholder.test", "::1"] {
                    let probe = mask_placeholders(&normalized, replacement);
                    if crate::curl_parser::parse_curl_command(&probe).is_ok() {
                        template_ok = true;
                        break;
                    }
                }
            }
            if !template_ok {
                // 捕获器未发现 token 级问题：以旧解析器的结论为准（URL / 方法 / GET+body / 超时 / 代理等）。
                errors.push(issue("CURL_PARSE", "curl", error.0.clone(), None, None));
            }
        }
    }
    let mut draft = default_request_draft();
    draft.http = http;
    let _ = &mut warnings;
    ParseDraftResult {
        draft,
        params,
        warnings,
        errors,
    }
}

// ---------------------------------------------------------------------------
// 旧任务 → 草稿
// ---------------------------------------------------------------------------

fn escape_braces(value: &str) -> String {
    value.replace("{{", "\\{{")
}

fn escape_rows(rows: &mut [KeyValueRow]) {
    for row in rows.iter_mut() {
        row.name = escape_braces(&row.name);
        row.value = escape_braces(&row.value);
        if let Some(raw) = &row.raw {
            row.raw = Some(escape_braces(raw));
        }
    }
}

/// 旧任务里的双花括号必须保持字面量：把 `{{` 转义为 `\{{`；JSON 正文转义后若不再合法则降级为 raw 以保留原字节。
fn escape_http_braces(http: &mut HttpDraft) {
    http.url = escape_braces(&http.url);
    escape_rows(&mut http.query);
    escape_rows(&mut http.headers);
    escape_rows(&mut http.cookies);
    escape_rows(&mut http.body.form);
    http.auth.token = escape_braces(&http.auth.token);
    http.auth.username = escape_braces(&http.auth.username);
    http.auth.password = escape_braces(&http.auth.password);
    http.auth.custom_header_name = escape_braces(&http.auth.custom_header_name);
    http.auth.custom_header_value = escape_braces(&http.auth.custom_header_value);
    http.body.text = escape_braces(&http.body.text);
    if http.body.kind == BodyKind::Json && serde_json::from_str::<Json>(&http.body.text).is_err() {
        http.body.kind = BodyKind::Raw;
    }
}

fn parse_task_options(raw: Option<&str>) -> OptionsDraft {
    // 直接复用 executor 的落库 options 解析（宽容缺字段、坏 JSON 回退默认、负超时忽略），
    // 保证旧任务转草稿与正式执行看到同一组选项。
    let options = crate::executor::parse_request_options(raw);
    OptionsDraft {
        timeout_ms: options.timeout_ms,
        proxy: options.proxy.unwrap_or_default(),
        proxy_authorization: options.proxy_authorization.unwrap_or_default(),
        follow_redirects: options.redirect.map(|mode| mode == RedirectMode::Follow),
        insecure: options.insecure,
    }
}

fn structured_header_rows(raw: Option<&str>) -> Vec<KeyValueRow> {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return Vec::new();
    };
    let mut rows: Vec<KeyValueRow> = Vec::new();
    let mut next = 1usize;
    if let Ok(Json::Object(map)) = serde_json::from_str::<Json>(text) {
        for (name, value) in map {
            let value_text = match value {
                Json::String(text) => text,
                other => other.to_string(),
            };
            rows.push(KeyValueRow {
                id: format!("h{next}"),
                name,
                value: value_text,
                enabled: true,
                raw: None,
                has_equals: None,
                source: Some("task".to_string()),
            });
            next += 1;
        }
        return rows;
    }
    // 兼容按行文本保存的旧格式（Name: value）。
    for line in text.split(['\r', '\n']) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(entry) = parse_header_line(trimmed) {
            rows.push(KeyValueRow {
                id: format!("h{next}"),
                name: entry.name,
                value: entry.value,
                enabled: true,
                raw: Some(trimmed.to_string()),
                has_equals: None,
                source: Some("task".to_string()),
            });
            next += 1;
        }
    }
    rows
}

fn legacy_http_draft(
    prefix: &str,
    curl_command: Option<&str>,
    url: &str,
    method: &str,
    headers: Option<&str>,
    body: Option<&str>,
    options: Option<&str>,
) -> (HttpDraft, Vec<FieldIssue>) {
    let mut warnings: Vec<FieldIssue> = Vec::new();

    if let Some(text) = curl_command.map(str::trim).filter(|text| !text.is_empty()) {
        let (mut http, _params, _capture_warnings, mut errors) = capture_curl(text);
        http.source = DraftSource::Task;
        http.raw_curl = Some(
            curl_command
                .unwrap_or(text)
                .to_string(),
        );
        // 先按当前规则校验原命令（未转义），再转义花括号；这样旧配置里的双花括号不会获得变量语义。
        let normalized = normalize_curl_input(text);
        if let Err(error) = crate::curl_parser::parse_curl_command(&normalized) {
            let already = errors
                .iter()
                .any(|item| item.message == error.0 || item.code == "CURL_TOKENIZE");
            if !already {
                errors.push(issue(
                    "LEGACY_CURL_INVALID",
                    format!("{prefix}.rawCurl"),
                    format!("旧任务原始 cURL 无法按当前规则解析：{}", error.0),
                    Some("已尽量还原可识别字段；未识别的参数不会自动发送".to_string()),
                    None,
                ));
            }
        }
        escape_http_braces(&mut http);
        // 旧任务正式执行（executor::request_spec）只读 request_options/precheck_options/
        // notify_options 列，不读 curl 文本里的 -k/-L/--max-time/-x。cURL 分支也必须用
        // 同一份落库 options 覆盖，否则「打开到接口调试/试跑」与定时正式执行不一致；
        // 列缺失或为 "{}" 时按默认值（继承全局）处理，与 executor 的解析规则一致。
        http.options = parse_task_options(options);
        for error in errors {
            warnings.push(error);
        }
        return (http, warnings);
    }

    warnings.push(issue(
        "LEGACY_NO_RAW_CURL",
        format!("{prefix}.rawCurl"),
        "旧任务没有原始 cURL，已从结构化字段还原；rawCurl 保持为空，不伪造原文",
        Some("可复制模板 cURL 或实际 cURL 查看当前请求".to_string()),
        None,
    ));

    let mut http = default_http_draft();
    http.source = DraftSource::Task;
    http.raw_curl = None;
    let (base, query_rows, _next) = split_url_query(url.trim());
    http.url = base;
    http.query = query_rows;
    let trimmed_method = method.trim();
    http.method = if trimmed_method.is_empty() {
        "GET".to_string()
    } else {
        trimmed_method.to_uppercase()
    };
    http.headers = structured_header_rows(headers);
    if url.trim().is_empty() {
        warnings.push(issue(
            "LEGACY_MISSING_URL",
            format!("{prefix}.url"),
            "旧任务缺少请求 URL，草稿中 URL 为空",
            None,
            None,
        ));
    }
    if let Some(text) = body {
        let content_type_is_json = http.headers.iter().any(|row| {
            row.enabled
                && row.name.trim().eq_ignore_ascii_case("content-type")
                && row.value.to_ascii_lowercase().contains("json")
        });
        let kind = if content_type_is_json && serde_json::from_str::<Json>(text).is_ok() {
            BodyKind::Json
        } else {
            BodyKind::Raw
        };
        http.body = BodyDraft {
            kind,
            text: text.to_string(),
            form: Vec::new(),
        };
    }
    http.options = parse_task_options(options);
    escape_http_braces(&mut http);
    (http, warnings)
}

fn parse_weekdays_legacy(raw: Option<&str>) -> Vec<i64> {
    fn push_day(days: &mut Vec<i64>, value: i64) {
        if (0..=6).contains(&value) && !days.contains(&value) {
            days.push(value);
        }
    }
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return Vec::new();
    };
    let mut days: Vec<i64> = Vec::new();
    if text.starts_with('[') {
        if let Ok(list) = serde_json::from_str::<Vec<Json>>(text) {
            for item in list {
                let value = item
                    .as_i64()
                    .or_else(|| item.as_str().and_then(|text| text.trim().parse::<i64>().ok()));
                if let Some(value) = value {
                    push_day(&mut days, value);
                }
            }
            days.sort_unstable();
            return days;
        }
    }
    for part in text.split(',') {
        if let Ok(value) = part.trim().parse::<i64>() {
            push_day(&mut days, value);
        }
    }
    days.sort_unstable();
    days
}

fn build_task_draft(task: &TaskRow) -> (RequestDraft, Vec<FieldIssue>) {
    let mut warnings: Vec<FieldIssue> = Vec::new();
    let (main_http, mut main_warnings) = legacy_http_draft(
        "http",
        task.curl_command.as_deref(),
        &task.request_url,
        &task.request_method,
        task.request_headers.as_deref(),
        task.request_body.as_deref(),
        task.request_options.as_deref(),
    );
    warnings.append(&mut main_warnings);

    let mut draft = default_request_draft();
    draft.http = main_http;
    draft.precheck_enabled = task.precheck_enabled != 0;
    if draft.precheck_enabled {
        let has_request = task
            .precheck_curl_command
            .as_deref()
            .map(|text| !text.trim().is_empty())
            .unwrap_or(false)
            || !task.precheck_url.as_deref().unwrap_or("").trim().is_empty();
        if has_request {
            let (precheck_http, mut precheck_warnings) = legacy_http_draft(
                "precheck",
                task.precheck_curl_command.as_deref(),
                task.precheck_url.as_deref().unwrap_or(""),
                task.precheck_method.as_deref().unwrap_or("GET"),
                task.precheck_headers.as_deref(),
                task.precheck_body.as_deref(),
                task.precheck_options.as_deref(),
            );
            warnings.append(&mut precheck_warnings);
            draft.precheck = Some(precheck_http);
        }
    }

    draft.notify_enabled = task.notify_enabled != 0;
    if draft.notify_enabled {
        let has_request = task
            .notify_curl_command
            .as_deref()
            .map(|text| !text.trim().is_empty())
            .unwrap_or(false)
            || !task.notify_url.as_deref().unwrap_or("").trim().is_empty();
        if has_request {
            let (notify_http, mut notify_warnings) = legacy_http_draft(
                "notify",
                task.notify_curl_command.as_deref(),
                task.notify_url.as_deref().unwrap_or(""),
                task.notify_method.as_deref().unwrap_or("GET"),
                task.notify_headers.as_deref(),
                task.notify_body.as_deref(),
                task.notify_options.as_deref(),
            );
            warnings.append(&mut notify_warnings);
            draft.notify = Some(notify_http);
        } else {
            warnings.push(issue(
                "LEGACY_NOTIFY_MISSING",
                "notify",
                "旧任务启用了通知但缺少通知请求配置，草稿中 notify 为空",
                None,
                None,
            ));
        }
    }

    draft.conditions = ConditionDraft {
        weekdays: parse_weekdays_legacy(task.precheck_weekdays.as_deref()),
        time_start: task.precheck_time_start.clone().unwrap_or_default(),
        time_end: task.precheck_time_end.clone().unwrap_or_default(),
        require_ac: task.precheck_require_ac != 0,
        require_network: task.precheck_require_network != 0,
        ip_pattern: task.precheck_ip_pattern.clone().unwrap_or_default(),
        day_type: match task.precheck_day_type.as_deref().unwrap_or("") {
            "workday" => "workday".to_string(),
            "offday" => "offday".to_string(),
            _ => String::new(),
        },
        expect_status: task
            .precheck_expect_status
            .map(|value| value.to_string())
            .unwrap_or_default(),
        expr: task.precheck_expr.clone().unwrap_or_default(),
    };
    draft.expect_status = task
        .expect_status
        .map(|value| value.to_string())
        .unwrap_or_default();
    draft.expect_body = task.expect_body.clone().unwrap_or_default();
    draft.expect_expr = task.expect_expr.clone().unwrap_or_default();
    (draft, warnings)
}

/// 旧任务 → 草稿：主/前置/通知优先用旧 `curl_command`，否则由结构化字段还原；补齐条件与判定。
/// 不伪造原始 cURL（结构化还原时 `rawCurl` 为 `None`）；旧配置里的 `{{...}}` 保持字面量。
pub fn task_request_draft(task: &TaskRow) -> RequestDraft {
    build_task_draft(task).0
}

/// 旧任务 → 草稿时的限制/缺失提示（缺原始 cURL、旧 cURL 无法解析、通知配置缺失等）。
pub fn task_draft_warnings(task: &TaskRow) -> Vec<FieldIssue> {
    build_task_draft(task).1
}
