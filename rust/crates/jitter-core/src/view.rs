//! 数据展示：声明式模板的解析、校验、取值与渲染。
//!
//! 设计见 `docs/superpowers/plans/2026-12-07-data-view-task.md`。
//! 这一层不碰数据库、不碰 HTTP：输入是**响应正文**，输出是**可直接渲染的字符串**，
//! 因此可以用真实响应（公司网关 `/v1/quota`）在单测里逐字断言。
//!
//! 三条硬约定（改代码前先读）：
//! 1. 百分比一律「先算出百分数，再 `{:.2}`」，不要先 round 再 format（两次舍入会漂）。
//! 2. `datetime` 的时区由调用方传入（`RenderOpts::offset_minutes`），测试才能与机器时区无关。
//! 3. 取值失败不报错、不让整块失败：该格给 `—`，同时塞一条 warning。

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, FixedOffset, Local, Timelike};
use serde::Serialize;
use serde_json::{json, Map as JsonMap, Value as Json};

pub const TEMPLATE_VERSION: i64 = 1;
pub const MAX_CARD_ITEMS: usize = 8;
pub const MAX_BLOCKS: usize = 8;
pub const MAX_TABLE_ROWS: usize = 100;
pub const DEFAULT_TABLE_ROWS: usize = 20;
pub const MAX_TREND_POINTS: usize = 60;
pub const DEFAULT_TREND_POINTS: usize = 10;

/// 支持的 format 名。未知值按 `text` 渲染并给一条 warning。
///
/// `date_progress` 是按当前日期算「已过多少」，不读响应字段：
/// `scale` 选 `month`（默认，30 天的月份 15 号 = 50%）/ `week` / `day`。
pub const FORMATS: [&str; 13] = [
    "text",
    "number",
    "token",
    "percent",
    "used_of_limit",
    "datetime",
    "duration",
    "bytes",
    "bool",
    "enum",
    "window",
    "json",
    "date_progress",
];

// ---------------------------------------------------------------------------
// 模板结构
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueLevel {
    Error,
    Warning,
}

#[derive(Debug, Clone, Serialize)]
pub struct TemplateIssue {
    pub path: String,
    pub message: String,
    pub level: IssueLevel,
}

fn error_issue(path: impl Into<String>, message: impl Into<String>) -> TemplateIssue {
    TemplateIssue {
        path: path.into(),
        message: message.into(),
        level: IssueLevel::Error,
    }
}

fn warning_issue(path: impl Into<String>, message: impl Into<String>) -> TemplateIssue {
    TemplateIssue {
        path: path.into(),
        message: message.into(),
        level: IssueLevel::Warning,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFrom {
    LatestSuccess,
    LatestAny,
}

#[derive(Debug, Clone)]
pub struct Tone {
    pub gte: f64,
    pub tone: String,
}

#[derive(Debug, Clone, Default)]
pub struct EnumEntry {
    pub label: String,
    pub tone: Option<String>,
}

/// 一个字段/列的取值与展示规则。
#[derive(Debug, Clone)]
pub struct FieldSpec {
    pub label: String,
    pub path: String,
    pub format: String,
    pub unit: Option<String>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub precision: Option<usize>,
    pub scale: Option<String>,
    pub input: Option<String>,
    pub true_label: Option<String>,
    pub false_label: Option<String>,
    pub enum_map: BTreeMap<String, EnumEntry>,
    pub compare: bool,
    pub tones: Vec<Tone>,
    /// 值下面的一行小字（例如每个窗口列各自的「重置」时间）。
    pub sub_path: Option<String>,
    pub sub_format: String,
    pub sub_prefix: Option<String>,
    /// 数字单位体系：`None` = 英文 K/M/B；`Some("zh")` = 中文 万/亿。
    pub token_unit: Option<String>,
}

impl FieldSpec {
    fn new(path: &str) -> Self {
        FieldSpec {
            label: String::new(),
            path: path.to_string(),
            format: "text".to_string(),
            unit: None,
            prefix: None,
            suffix: None,
            precision: None,
            scale: None,
            input: None,
            true_label: None,
            false_label: None,
            enum_map: BTreeMap::new(),
            compare: false,
            tones: Vec::new(),
            sub_path: None,
            sub_format: "text".to_string(),
            sub_prefix: None,
            token_unit: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CardSpec {
    pub title: Option<String>,
    pub items: Vec<FieldSpec>,
}

#[derive(Debug, Clone)]
pub enum Block {
    Kpi {
        title: Option<String>,
        fields: Vec<FieldSpec>,
    },
    Fields {
        title: Option<String>,
        auto: bool,
        fields: Vec<FieldSpec>,
    },
    Table {
        title: Option<String>,
        path: String,
        columns: Vec<FieldSpec>,
        auto_columns: bool,
        max_rows: usize,
        empty_text: Option<String>,
    },
    Status {
        title: Option<String>,
        label: Option<String>,
        field: FieldSpec,
    },
    Trend {
        title: Option<String>,
        field: FieldSpec,
        limit: usize,
    },
    Text {
        title: Option<String>,
        content: Option<String>,
        path: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct ViewTemplate {
    pub version: i64,
    /// `{"version":1,"auto":true}`：按响应形状现场推断。
    pub auto: bool,
    pub name: Option<String>,
    /// 只渲染这些模型（对 `models` 数组生效）；空 = 不过滤。
    pub models: Vec<String>,
    pub source: SourceFrom,
    pub card: Option<CardSpec>,
    pub blocks: Vec<Block>,
}

impl ViewTemplate {
    /// 是否需要读历史响应（有 compare 或 trend 时）。
    pub fn needs_history(&self) -> bool {
        if let Some(card) = &self.card {
            if card.items.iter().any(|item| item.compare) {
                return true;
            }
        }
        self.blocks.iter().any(|block| match block {
            Block::Trend { .. } => true,
            Block::Kpi { fields, .. } => fields.iter().any(|field| field.compare),
            Block::Fields { fields, .. } => fields.iter().any(|field| field.compare),
            Block::Table { columns, .. } => columns.iter().any(|field| field.compare),
            Block::Status { field, .. } => field.compare,
            Block::Text { .. } => false,
        })
    }

    /// 第一个趋势块（路径 / format / scale / 点数），供调用方预先取样。
    pub fn trend_request(&self) -> Option<(&str, &str, Option<&str>, usize)> {
        for block in &self.blocks {
            if let Block::Trend { field, limit, .. } = block {
                return Some((field.path.as_str(), field.format.as_str(), field.scale.as_deref(), *limit));
            }
        }
        None
    }

    /// 卡片候选字段（任务里再挑 1–3 个）。
    pub fn card_items(&self) -> &[FieldSpec] {
        self.card.as_ref().map(|card| card.items.as_slice()).unwrap_or(&[])
    }
}

// ---------------------------------------------------------------------------
// 模板解析
// ---------------------------------------------------------------------------

/// 解析模板。`Err` 里只放 error 级问题；`Ok` 的第二项是 warning。
pub fn parse_template(raw: &str) -> Result<(ViewTemplate, Vec<TemplateIssue>), Vec<TemplateIssue>> {
    let mut issues: Vec<TemplateIssue> = Vec::new();
    let value: Json = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(error) => {
            return Err(vec![error_issue(
                "模板",
                format!("不是合法 JSON：{error}"),
            )]);
        }
    };
    if !value.is_object() {
        return Err(vec![error_issue("模板", "模板根节点必须是 JSON 对象")]);
    }

    let version = value.get("version").and_then(Json::as_i64).unwrap_or(0);
    if version != TEMPLATE_VERSION {
        return Err(vec![error_issue(
            "version",
            format!("目前只支持 version = {TEMPLATE_VERSION}"),
        )]);
    }

    let auto = value.get("auto").and_then(Json::as_bool).unwrap_or(false);
    let name = value
        .get("name")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let source = match value.get("source").and_then(|source| source.get("from")).and_then(Json::as_str) {
        Some("latest_any") => SourceFrom::LatestAny,
        Some("latest_success") | None => SourceFrom::LatestSuccess,
        Some(other) => {
            issues.push(warning_issue(
                "source.from",
                format!("未知取值 {other}，按 latest_success 处理"),
            ));
            SourceFrom::LatestSuccess
        }
    };
    let models = value
        .get("models")
        .and_then(Json::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Json::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let card = match value.get("card") {
        None | Some(Json::Null) => None,
        Some(card_value) => {
            let items_value = card_value.get("items").and_then(Json::as_array);
            let mut items = Vec::new();
            if let Some(list) = items_value {
                if list.len() > MAX_CARD_ITEMS {
                    issues.push(warning_issue(
                        "card.items",
                        format!("最多 {MAX_CARD_ITEMS} 个，多余的已忽略"),
                    ));
                }
                for (index, item) in list.iter().take(MAX_CARD_ITEMS).enumerate() {
                    let item_path = format!("card.items[{index}]");
                    if let Some(spec) = parse_field(item, &item_path, &mut issues) {
                        items.push(spec);
                    }
                }
            }
            Some(CardSpec {
                title: card_value
                    .get("title")
                    .and_then(Json::as_str)
                    .map(str::to_string),
                items,
            })
        }
    };

    let mut blocks = Vec::new();
    let blocks_value = value.get("blocks");
    if auto {
        if blocks_value.is_some() {
            issues.push(warning_issue("blocks", "auto 模板不需要 blocks，已忽略"));
        }
    } else {
        let Some(list) = blocks_value.and_then(Json::as_array) else {
            return Err(vec![error_issue("blocks", "必须是非空数组")]);
        };
        if list.is_empty() {
            return Err(vec![error_issue("blocks", "必须是非空数组")]);
        }
        if list.len() > MAX_BLOCKS {
            issues.push(warning_issue(
                "blocks",
                format!("最多 {MAX_BLOCKS} 个，多余的已忽略"),
            ));
        }
        for (index, item) in list.iter().take(MAX_BLOCKS).enumerate() {
            let block_path = format!("blocks[{index}]");
            match parse_block(item, &block_path, &mut issues) {
                Some(block) => blocks.push(block),
                None => {
                    // parse_block 已经把 error 写进 issues；这里只要确保模板整体被拒。
                }
            }
        }
        if blocks.is_empty() {
            issues.push(error_issue("blocks", "没有可用的块"));
        }
    }

    // 卡片的字段错误也要让整份模板被拒，避免存进去一个半残模板。
    if issues.iter().any(|issue| issue.level == IssueLevel::Error) {
        return Err(issues);
    }

    Ok((
        ViewTemplate {
            version,
            auto,
            name,
            models,
            source,
            card,
            blocks,
        },
        issues,
    ))
}

fn parse_field(value: &Json, path: &str, issues: &mut Vec<TemplateIssue>) -> Option<FieldSpec> {
    let Some(object) = value.as_object() else {
        issues.push(error_issue(path, "必须是 JSON 对象"));
        return None;
    };
    let Some(raw_path) = object.get("path").and_then(Json::as_str) else {
        issues.push(error_issue(path, "缺少 path（字符串）"));
        return None;
    };
    if raw_path.trim().is_empty() {
        issues.push(error_issue(path, "path 不能为空"));
        return None;
    }
    if let Err(message) = parse_path(raw_path) {
        issues.push(error_issue(path, message));
        return None;
    }

    let mut spec = FieldSpec::new(raw_path.trim());
    spec.label = object
        .get("label")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_label(raw_path));

    if let Some(format) = object.get("format").and_then(Json::as_str) {
        let format = format.trim();
        if FORMATS.contains(&format) {
            spec.format = format.to_string();
        } else {
            issues.push(warning_issue(
                format!("{path}.format"),
                format!("未知格式 {format}，按 text 渲染"),
            ));
        }
    }
    spec.token_unit = object
        .get("tokenUnit")
        .and_then(Json::as_str)
        .and_then(canonical_token_unit)
        .map(str::to_string);
    spec.unit = text_of(object, "unit");
    spec.prefix = text_of(object, "prefix");
    spec.suffix = text_of(object, "suffix");
    spec.precision = object
        .get("precision")
        .and_then(Json::as_u64)
        .map(|value| (value as usize).min(6));
    spec.scale = text_of(object, "scale");
    spec.input = text_of(object, "input");
    spec.true_label = text_of(object, "trueLabel");
    spec.false_label = text_of(object, "falseLabel");
    spec.compare = object
        .get("compare")
        .and_then(Json::as_str)
        .map(|value| value == "prev_success")
        .unwrap_or(false);

    // 副行（值是对象/数组时不显示，保持简单）。
    if let Some(raw) = object.get("subPath").and_then(Json::as_str) {
        let raw = raw.trim();
        if raw.is_empty() {
            issues.push(error_issue(format!("{path}.subPath"), "不能为空"));
            return None;
        }
        if let Err(message) = parse_path(raw) {
            issues.push(error_issue(format!("{path}.subPath"), message));
            return None;
        }
        let sub_format = object
            .get("subFormat")
            .and_then(Json::as_str)
            .map(str::trim)
            .unwrap_or("text");
        if !FORMATS.contains(&sub_format) {
            issues.push(warning_issue(
                format!("{path}.subFormat"),
                format!("未知格式 {sub_format}，按 text 渲染"),
            ));
        }
        spec.sub_path = Some(raw.to_string());
        if FORMATS.contains(&sub_format) {
            spec.sub_format = sub_format.to_string();
        }
        spec.sub_prefix = object
            .get("subPrefix")
            .and_then(Json::as_str)
            .map(str::to_string);
    }

    if let Some(map) = object.get("enum").and_then(Json::as_object) {
        for (key, entry) in map {
            let (label, tone) = match entry {
                Json::Object(fields) => (
                    fields
                        .get("label")
                        .and_then(Json::as_str)
                        .unwrap_or(key.as_str())
                        .to_string(),
                    fields.get("tone").and_then(Json::as_str).map(str::to_string),
                ),
                Json::String(text) => (text.clone(), None),
                _ => (key.clone(), None),
            };
            spec.enum_map.insert(key.clone(), EnumEntry { label, tone });
        }
    }

    if let Some(tones) = object.get("tones").and_then(Json::as_array) {
        for tone in tones {
            let Some(gte) = tone.get("gte").and_then(as_number) else {
                issues.push(warning_issue(
                    format!("{path}.tones"),
                    "缺少 gte（数字），该项已忽略",
                ));
                continue;
            };
            let Some(name) = tone.get("tone").and_then(Json::as_str) else {
                issues.push(warning_issue(
                    format!("{path}.tones"),
                    "缺少 tone（字符串），该项已忽略",
                ));
                continue;
            };
            spec.tones.push(Tone {
                gte,
                tone: name.to_string(),
            });
        }
        spec.tones.sort_by(|left, right| {
            left.gte
                .partial_cmp(&right.gte)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }

    Some(spec)
}

fn parse_block(value: &Json, path: &str, issues: &mut Vec<TemplateIssue>) -> Option<Block> {
    let Some(object) = value.as_object() else {
        issues.push(error_issue(path, "必须是 JSON 对象"));
        return None;
    };
    let Some(kind) = object.get("type").and_then(Json::as_str) else {
        issues.push(error_issue(path, "缺少 type"));
        return None;
    };
    let title = text_of(object, "title");

    match kind {
        "kpi" | "fields" => {
            let auto = object.get("auto").and_then(Json::as_bool).unwrap_or(false);
            let mut fields = Vec::new();
            if let Some(list) = object.get("fields").and_then(Json::as_array) {
                for (index, item) in list.iter().enumerate() {
                    let item_path = format!("{path}.fields[{index}]");
                    if let Some(spec) = parse_field(item, &item_path, issues) {
                        fields.push(spec);
                    }
                }
            }
            if kind == "kpi" {
                if fields.is_empty() {
                    issues.push(error_issue(format!("{path}.fields"), "kpi 至少需要 1 个字段"));
                    return None;
                }
                if fields.len() > 4 {
                    issues.push(warning_issue(
                        format!("{path}.fields"),
                        "kpi 最多 4 个字段，多余的已忽略",
                    ));
                    fields.truncate(4);
                }
                Some(Block::Kpi { title, fields })
            } else {
                if !auto && fields.is_empty() {
                    issues.push(error_issue(
                        format!("{path}.fields"),
                        "fields 需要 fields 或 auto:true",
                    ));
                    return None;
                }
                Some(Block::Fields { title, auto, fields })
            }
        }
        "table" => {
            let Some(rows_path) = object.get("path").and_then(Json::as_str) else {
                issues.push(error_issue(format!("{path}.path"), "table 需要 path（数组）"));
                return None;
            };
            if let Err(message) = parse_path(rows_path) {
                issues.push(error_issue(format!("{path}.path"), message));
                return None;
            }
            let auto_columns = object
                .get("autoColumns")
                .and_then(Json::as_bool)
                .unwrap_or(false);
            let mut columns = Vec::new();
            if let Some(list) = object.get("columns").and_then(Json::as_array) {
                for (index, item) in list.iter().enumerate() {
                    let item_path = format!("{path}.columns[{index}]");
                    if let Some(spec) = parse_field(item, &item_path, issues) {
                        columns.push(spec);
                    }
                }
            }
            if columns.is_empty() && !auto_columns {
                issues.push(error_issue(
                    format!("{path}.columns"),
                    "table 需要 columns 或 autoColumns:true",
                ));
                return None;
            }
            let max_rows = object
                .get("maxRows")
                .and_then(Json::as_u64)
                .map(|value| (value as usize).clamp(1, MAX_TABLE_ROWS))
                .unwrap_or(DEFAULT_TABLE_ROWS);
            Some(Block::Table {
                title,
                path: rows_path.trim().to_string(),
                columns,
                auto_columns,
                max_rows,
                empty_text: text_of(object, "emptyText"),
            })
        }
        "status" => {
            let mut spec = match parse_field(value, path, issues) {
                Some(spec) => spec,
                None => return None,
            };
            spec.label = text_of(object, "label").unwrap_or_else(|| spec.label.clone());
            Some(Block::Status {
                title,
                label: text_of(object, "label"),
                field: spec,
            })
        }
        "trend" => {
            let Some(field) = parse_field(value, path, issues) else {
                return None;
            };
            let limit = object
                .get("limit")
                .and_then(Json::as_u64)
                .map(|value| value as usize)
                .unwrap_or(DEFAULT_TREND_POINTS);
            if !(2..=MAX_TREND_POINTS).contains(&limit) {
                issues.push(error_issue(
                    format!("{path}.limit"),
                    format!("limit 必须在 2–{MAX_TREND_POINTS} 之间"),
                ));
                return None;
            }
            Some(Block::Trend {
                title,
                field,
                limit,
            })
        }
        "text" => {
            let content = text_of(object, "content");
            let content_path = text_of(object, "path");
            if content.is_none() && content_path.is_none() {
                issues.push(error_issue(
                    path,
                    "text 需要 content 或 path",
                ));
                return None;
            }
            if let Some(raw) = content_path.as_deref() {
                if let Err(message) = parse_path(raw) {
                    issues.push(error_issue(format!("{path}.path"), message));
                    return None;
                }
            }
            Some(Block::Text {
                title,
                content,
                path: content_path,
            })
        }
        other => {
            issues.push(error_issue(
                format!("{path}.type"),
                format!("未知块类型 {other}（支持 kpi / fields / table / status / trend / text）"),
            ));
            None
        }
    }
}

fn text_of(object: &JsonMap<String, Json>, key: &str) -> Option<String> {
    object
        .get(key)
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn default_label(path: &str) -> String {
    let tail = path
        .rsplit(['.', ']'])
        .find(|part| !part.is_empty() && *part != "[")
        .unwrap_or(path);
    tail.trim_matches(|c| c == '[' || c == ']').to_string()
}

// ---------------------------------------------------------------------------
// 路径
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Segment {
    Key(String),
    Index(usize),
    All,
    Filter(String, Json),
}

/// 解析路径：`$.a.b`、`a.b`、`list[0]`、`list[*]`、`list[key=value]`。
///
/// 段名允许数字开头（`windows.5h`）；方括号里的值读到 `]` 为止，
/// 因此 `[model=glm-5.3-flash]` 不会被点号切断。
pub fn parse_path(raw: &str) -> Result<Vec<Segment>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("路径不能为空".to_string());
    }
    let mut body = raw;
    if let Some(rest) = body.strip_prefix('$') {
        body = rest;
    }
    if let Some(rest) = body.strip_prefix('.') {
        body = rest;
    }
    if body.is_empty() {
        return Ok(Vec::new());
    }

    let chars: Vec<char> = body.chars().collect();
    let mut segments = Vec::new();
    let mut buffer = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        match chars[index] {
            '.' => {
                // 方括号后面紧跟的 `.` 是分隔符，不该产生空段名。
                if !buffer.is_empty() {
                    segments.push(Segment::Key(std::mem::take(&mut buffer)));
                }
                index += 1;
            }
            '[' => {
                if !buffer.is_empty() {
                    segments.push(Segment::Key(std::mem::take(&mut buffer)));
                }
                let close = chars[index + 1..]
                    .iter()
                    .position(|c| *c == ']')
                    .map(|offset| index + 1 + offset);
                let Some(end) = close else {
                    return Err(format!("路径 {raw} 的 [ 没有闭合"));
                };
                let inner: String = chars[index + 1..end].iter().collect();
                let inner = inner.trim();
                if inner == "*" {
                    segments.push(Segment::All);
                } else if let Ok(value) = inner.parse::<usize>() {
                    segments.push(Segment::Index(value));
                } else if let Some(position) = inner.find('=') {
                    let key = inner[..position].trim();
                    if key.is_empty() {
                        return Err(format!("路径 {raw} 的筛选条件缺少字段名"));
                    }
                    segments.push(Segment::Filter(
                        key.to_string(),
                        literal(inner[position + 1..].trim()),
                    ));
                } else {
                    return Err(format!(
                        "路径 {raw} 的 [{inner}] 无法识别（只支持 *、下标、key=value）"
                    ));
                }
                index = end + 1;
            }
            other => {
                buffer.push(other);
                index += 1;
            }
        }
    }
    if !buffer.is_empty() {
        segments.push(Segment::Key(buffer));
    }
    if segments.is_empty() {
        return Err(format!("路径 {raw} 没有任何有效段"));
    }
    Ok(segments)
}

fn literal(raw: &str) -> Json {
    let text = raw.trim().trim_matches('"').trim_matches('\'');
    if text.eq_ignore_ascii_case("true") {
        return Json::Bool(true);
    }
    if text.eq_ignore_ascii_case("false") {
        return Json::Bool(false);
    }
    if let Ok(value) = text.parse::<i64>() {
        return Json::from(value);
    }
    if text
        .chars()
        .all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == '+')
    {
        if let Ok(value) = text.parse::<f64>() {
            return Json::from(value);
        }
    }
    Json::String(text.to_string())
}

fn scalar_eq(left: &Json, right: &Json) -> bool {
    match (left, right) {
        (Json::String(a), Json::String(b)) => a == b,
        (Json::Number(a), Json::Number(b)) => a.as_f64() == b.as_f64(),
        (Json::Bool(a), Json::Bool(b)) => a == b,
        (Json::Null, Json::Null) => true,
        // 接口把数字写成字符串、或模板里写 "1" 对比 1，都算相等。
        (Json::String(text), Json::Number(_)) | (Json::Number(_), Json::String(text)) => {
            let parsed = text.trim().parse::<f64>().ok();
            let other = match (left, right) {
                (Json::String(_), Json::Number(number)) => number.as_f64(),
                (Json::Number(number), Json::String(_)) => number.as_f64(),
                _ => None,
            };
            matches!((parsed, other), (Some(a), Some(b)) if a == b)
        }
        _ => false,
    }
}

/// 按路径取值；取不到返回 `Ok(None)`，路径本身写错返回 `Err`。
pub fn lookup<'a>(root: &'a Json, path: &str) -> Result<Option<&'a Json>, String> {
    let segments = parse_path(path)?;
    let mut current = root;
    for segment in &segments {
        match segment {
            Segment::Key(key) => {
                current = match current {
                    Json::Object(map) => match map.get(key) {
                        Some(value) => value,
                        None => return Ok(None),
                    },
                    Json::Array(items) => match key.parse::<usize>().ok().and_then(|index| items.get(index)) {
                        Some(value) => value,
                        None => return Ok(None),
                    },
                    _ => return Ok(None),
                };
            }
            Segment::Index(index) => {
                current = match current {
                    Json::Array(items) => match items.get(*index) {
                        Some(value) => value,
                        None => return Ok(None),
                    },
                    _ => return Ok(None),
                };
            }
            // `[*]` 表示「这个数组本身」，交给 table 逐行展开。
            Segment::All => {}
            Segment::Filter(key, want) => {
                let Json::Array(items) = current else {
                    return Ok(None);
                };
                let mut found = None;
                for item in items {
                    if let Some(value) = item.get(key.as_str()) {
                        if scalar_eq(value, want) {
                            found = Some(item);
                            break;
                        }
                    }
                }
                match found {
                    Some(value) => current = value,
                    None => return Ok(None),
                }
            }
        }
    }
    Ok(Some(current))
}

// ---------------------------------------------------------------------------
// 取值与渲染
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderMode {
    /// 任务卡：只要百分比（`1.81%`）。
    Card,
    /// 详情：`3.62M / 200M (1.81%)`。
    Detail,
}

#[derive(Debug, Clone)]
pub struct RenderOpts {
    pub offset_minutes: i32,
    pub now_ms: i64,
    pub body_limit_bytes: usize,
    pub stale: bool,
}

impl Default for RenderOpts {
    fn default() -> Self {
        RenderOpts {
            offset_minutes: 8 * 60,
            now_ms: 0,
            body_limit_bytes: 100 * 1024,
            stale: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedItem {
    pub label: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    /// 已格式化好的百分比（`39.62%`），前端用粗体/主色醒目展示。
    #[serde(rename = "percentText", skip_serializing_if = "Option::is_none")]
    pub percent_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    /// 值下面的一行小字（例如每个窗口列自己的「重置」时间）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedBlock {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub body: Json,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedView {
    pub card: Vec<ResolvedItem>,
    pub blocks: Vec<ResolvedBlock>,
    pub warnings: Vec<String>,
    pub stale: bool,
}

/// 一条用于渲染的样本（一次成功执行的响应）。
#[derive(Debug, Clone, Default)]
pub struct Sample {
    pub log_id: i64,
    pub executed_at: i64,
    pub status: Option<i64>,
    pub duration_ms: Option<i64>,
    pub body: Option<String>,
}

impl Sample {
    pub fn parsed(&self) -> Result<Json, String> {
        let Some(body) = self.body.as_deref() else {
            return Err("该次响应的正文不可用".to_string());
        };
        if body.trim().is_empty() {
            return Err("该次响应的正文为空".to_string());
        }
        serde_json::from_str::<Json>(body).map_err(|error| format!("响应不是合法 JSON：{error}"))
    }
}

struct RenderCtx<'a> {
    opts: &'a RenderOpts,
    previous: Option<&'a Json>,
    models: Vec<String>,
    warnings: Vec<String>,
}

/// 渲染整个看板。
pub fn resolve(
    template: &ViewTemplate,
    sample: Option<&Sample>,
    previous: Option<&Sample>,
    trend: &[(i64, f64)],
    opts: &RenderOpts,
) -> ResolvedView {
    // 上一次成功响应先落成局部变量：`RenderCtx` 里的 `previous` 借用它，不能借用临时值。
    let previous_root = previous.and_then(|item| item.parsed().ok());
    let mut ctx = RenderCtx {
        opts,
        previous: previous_root.as_ref(),
        models: template.models.clone(),
        warnings: Vec::new(),
    };
    let mut stale = opts.stale;
    let mut blocks = Vec::new();
    let mut card = Vec::new();

    let parsed = match sample {
        Some(sample) => match sample.parsed() {
            Ok(value) => Some(value),
            Err(message) => {
                ctx.warnings.push(message);
                if let Some(body) = sample.body.as_deref() {
                    if body.len() >= opts.body_limit_bytes.saturating_sub(opts.body_limit_bytes / 20) {
                        ctx.warnings.push(format!(
                            "响应可能因超过 {} KB 被截断，可在配置里调大 logBodyLimitBytes",
                            opts.body_limit_bytes / 1024
                        ));
                    }
                }
                stale = true;
                None
            }
        },
        None => {
            ctx.warnings.push("还没有可渲染的成功响应".to_string());
            stale = true;
            None
        }
    };

    if let Some(root) = parsed.as_ref() {
        if let Some(card_spec) = &template.card {
            card = render_items(&card_spec.items, root, &mut ctx, RenderMode::Card);
            // 取不到值的徽标直接不显示，不提示。
            card.retain(|item| !item.text.trim().is_empty() && item.text != "—");
        }
        if template.auto {
            blocks.extend(auto_blocks(root, &mut ctx));
        } else {
            for block in &template.blocks {
                if let Some(resolved) = render_block(block, root, trend, &mut ctx) {
                    blocks.push(resolved);
                }
            }
        }
    }

    ResolvedView {
        card,
        blocks,
        warnings: ctx.warnings,
        stale,
    }
}

/// 只渲染卡片（任务列表里用，避免算整块看板）。
pub fn resolve_card(template: &ViewTemplate, sample: Option<&Sample>, opts: &RenderOpts) -> Vec<ResolvedItem> {
    let Some(sample) = sample else {
        return Vec::new();
    };
    let Ok(root) = sample.parsed() else {
        return Vec::new();
    };
    let mut ctx = RenderCtx {
        opts,
        previous: None,
        models: template.models.clone(),
        warnings: Vec::new(),
    };
    match &template.card {
        Some(card) => {
            let mut items = render_items(&card.items, &root, &mut ctx, RenderMode::Card);
            // 取不到值的徽标直接不显示，不提示（表格里仍有完整信息）。
            items.retain(|item| !item.text.trim().is_empty() && item.text != "—");
            items
        }
        None => Vec::new(),
    }
}

fn render_items(
    specs: &[FieldSpec],
    root: &Json,
    ctx: &mut RenderCtx<'_>,
    mode: RenderMode,
) -> Vec<ResolvedItem> {
    specs
        .iter()
        .map(|spec| render_item(spec, root, ctx, mode))
        .collect()
}

fn render_item(spec: &FieldSpec, root: &Json, ctx: &mut RenderCtx<'_>, mode: RenderMode) -> ResolvedItem {
    // 取不到值就静默降级（显示 —），不打扰用户：不记"路径不存在"这类提示。
    let value = lookup(root, &spec.path).ok().flatten();
    let mut rendered = render_value(spec, value, ctx.opts, mode);
    let previous_root = ctx.previous;
    let previous_value = previous_root.and_then(|root| lookup(root, &spec.path).ok().flatten());
    apply_compare(spec, &mut rendered, previous_value);
    ResolvedItem {
        label: spec.label.clone(),
        text: rendered.text,
        full: rendered.full,
        percent: rendered.percent,
        percent_text: rendered.percent_text,
        tone: rendered.tone,
        sub: rendered.sub.take().or_else(|| render_sub(spec, root, ctx.opts)),
    }
}

/// 渲染副行（值下面那行小字）；没有配置或取不到值时返回 None。
fn render_sub(spec: &FieldSpec, root: &Json, opts: &RenderOpts) -> Option<String> {
    let path = spec.sub_path.as_deref()?;
    let value = lookup(root, path).ok().flatten()?;
    let mut sub_spec = FieldSpec::new(path);
    sub_spec.format = spec.sub_format.clone();
    let rendered = render_value(&sub_spec, Some(value), opts, RenderMode::Detail);
    if rendered.text.is_empty() || rendered.text == "—" {
        return None;
    }
    Some(match spec.sub_prefix.as_deref() {
        Some(prefix) if !prefix.is_empty() => format!("{prefix}{}", rendered.text),
        _ => rendered.text,
    })
}

struct Rendered {
    text: String,
    full: Option<String>,
    percent: Option<f64>,
    /// 已格式化好的百分比（`39.62%`），前端用来做醒目展示。
    percent_text: Option<String>,
    number: Option<f64>,
    tone: Option<String>,
    /// 由格式本身产生的副行（例如时间进度的「第 15 天 / 共 30 天」）。
    /// 优先于模板里的 `subPath`（那个只能从响应里取）。
    sub: Option<String>,
}

/// 某年某月有多少天（不引额外依赖：用「下个月 1 号 − 本月 1 号」）。
fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month >= 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    match (
        chrono::NaiveDate::from_ymd_opt(year, month, 1),
        chrono::NaiveDate::from_ymd_opt(next_year, next_month, 1),
    ) {
        (Some(first), Some(next)) => (next - first).num_days().max(1) as u32,
        _ => 30,
    }
}

/// 时间进度：按当前日期算「已经过去多少」，**不依赖响应里的任何字段**。
///
/// 口径按用户的原话：30 天的月份，15 号就是 50%。所以用「当月第几天 ÷ 当月天数」，
/// 而不是时间戳差值——后者会把几点几分也算进去，和「15 号 = 50%」对不上。
///
/// `scale` 选窗口：`month`（默认）/ `week` / `day`。
fn render_date_progress(spec: &FieldSpec, opts: &RenderOpts) -> Rendered {
    let mut out = Rendered {
        text: "—".to_string(),
        full: None,
        percent: None,
        percent_text: None,
        number: None,
        tone: None,
        sub: None,
    };
    let now_ms = if opts.now_ms > 0 {
        opts.now_ms
    } else {
        Local::now().timestamp_millis()
    };
    let Some(local) = to_local(now_ms, opts.offset_minutes) else {
        return out;
    };
    let (elapsed, total, sub) = match spec.scale.as_deref().unwrap_or("month") {
        "day" => {
            let minutes = local.hour() as f64 * 60.0 + local.minute() as f64;
            (
                minutes,
                24.0 * 60.0,
                format!("第 {} 小时 / 共 24 小时", local.hour() + 1),
            )
        }
        "week" => {
            let day = local.weekday().num_days_from_monday() as f64 + 1.0;
            (day, 7.0, format!("第 {day:.0} 天 / 共 7 天"))
        }
        _ => {
            let day = local.day() as f64;
            let days = days_in_month(local.year(), local.month()) as f64;
            (day, days, format!("第 {day:.0} 天 / 共 {days:.0} 天"))
        }
    };
    if total <= 0.0 {
        return out;
    }
    let percent = (elapsed / total * 100.0).clamp(0.0, 100.0);
    out.percent = Some(percent);
    out.number = Some(percent);
    out.text = format!("{percent:.2}%");
    out.full = Some(format!("{percent:.2}%（{sub}）"));
    out.sub = Some(sub);
    out
}

fn render_value(spec: &FieldSpec, value: Option<&Json>, opts: &RenderOpts, mode: RenderMode) -> Rendered {
    // 时间进度不依赖响应里的任何字段：它只跟当前日期有关，所以放在取不到值的判断之前。
    if spec.format == "date_progress" {
        return render_date_progress(spec, opts);
    }
    let mut out = Rendered {
        text: "—".to_string(),
        full: None,
        percent: None,
        percent_text: None,
        number: None,
        tone: None,
        sub: None,
    };
    let Some(value) = value else {
        return out;
    };

    match spec.format.as_str() {
        "used_of_limit" => {
            let used = value.get("used").and_then(as_number);
            let limit = value.get("limit").and_then(as_number);
            out.number = used;
            match (used, limit) {
                (Some(used), Some(limit)) if limit > 0.0 => {
                    let percent = used / limit * 100.0;
                    out.percent = Some(percent);
                    // 卡片只要百分比；详情把百分比拆成独立字段，前端好做醒目展示。
                    out.text = if mode == RenderMode::Card {
                        format!("{percent:.2}%")
                    } else {
                        format!(
                            "{} / {}",
                            token_text_with(spec.token_unit.as_deref(), used),
                            token_text_with(spec.token_unit.as_deref(), limit)
                        )
                    };
                    if mode != RenderMode::Card {
                        out.percent_text = Some(format!("{percent:.2}%"));
                    }
                    out.full = Some(format!(
                        "{} / {} ({percent:.2}%)",
                        int_text(used),
                        int_text(limit)
                    ));
                }
                (Some(used), Some(_)) => {
                    out.text = if mode == RenderMode::Card {
                        "不限".to_string()
                    } else {
                        format!(
                            "{} / 不限",
                            token_text_with(spec.token_unit.as_deref(), used)
                        )
                    };
                    out.full = Some(format!("{} / 不限", int_text(used)));
                }
                (Some(used), None) => {
                    out.text = token_text(used);
                    out.full = Some(int_text(used));
                }
                _ => {}
            }
        }
        "window" => {
            if value.is_null() {
                out.text = "窗口外，不计数".to_string();
                return out;
            }
            let name = value.get("name").and_then(Json::as_str).unwrap_or("");
            let end = value.get("end").and_then(Json::as_str).unwrap_or("");
            let start = value
                .get("start")
                .and_then(|item| parse_time(item, Some("iso")))
                .map(|ms| fmt_clock(ms, opts.offset_minutes))
                .unwrap_or_default();
            // 注意：`end` 是接口已经格式化好的本地时间串，绝不能再转时区。
            out.text = format!("{name} {start}–{end}").trim().to_string();
            if let Some(reset) = value.get("reset_at").and_then(|item| parse_time(item, None)) {
                out.full = Some(format!(
                    "{} · {} 重新计数",
                    out.text,
                    fmt_datetime(reset, opts.now_ms, opts.offset_minutes)
                ));
            }
            out.full = out.full.or_else(|| Some(out.text.clone()));
        }
        "datetime" => {
            if let Some(ms) = parse_time(value, spec.input.as_deref()) {
                out.text = fmt_datetime(ms, opts.now_ms, opts.offset_minutes);
                out.full = Some(fmt_absolute(ms, opts.offset_minutes));
            }
        }
        "percent" => {
            if let Some(number) = as_number(value) {
                let percent = if spec.scale.as_deref() == Some("percent") {
                    number
                } else {
                    number * 100.0
                };
                out.percent = Some(percent);
                out.number = Some(percent);
                out.text = format!("{percent:.2}%");
            }
        }
        "number" => {
            if let Some(number) = as_number(value) {
                out.number = Some(number);
                let precision = spec.precision.unwrap_or(0);
                out.text = format!(
                    "{}{}{}",
                    spec.prefix.clone().unwrap_or_default(),
                    thousands(number, precision),
                    suffix_text(spec)
                );
                out.full = Some(out.text.clone());
            }
        }
        "token" => {
            if let Some(number) = as_number(value) {
                out.number = Some(number);
                out.text = format!(
                    "{}{}",
                    spec.prefix.clone().unwrap_or_default(),
                    token_text_with(spec.token_unit.as_deref(), number)
                );
                out.full = Some(int_text(number));
            }
        }
        "duration" => {
            if let Some(number) = as_number(value) {
                out.number = Some(number);
                out.text = duration_text(number);
            }
        }
        "bytes" => {
            if let Some(number) = as_number(value) {
                out.number = Some(number);
                out.text = bytes_text(number);
            }
        }
        "bool" => {
            let truth = value.as_bool().unwrap_or_else(|| as_number(value).map(|n| n != 0.0).unwrap_or(false));
            out.text = if truth {
                spec.true_label.clone().unwrap_or_else(|| "是".to_string())
            } else {
                spec.false_label.clone().unwrap_or_else(|| "否".to_string())
            };
        }
        "enum" => {
            let key = scalar_key(value);
            match spec.enum_map.get(&key) {
                Some(entry) => {
                    out.text = entry.label.clone();
                    out.tone = entry.tone.clone();
                }
                None => out.text = key,
            }
        }
        "json" => {
            out.text = serde_json::to_string(value).unwrap_or_else(|_| "—".to_string());
        }
        _ => {
            out.text = match value {
                Json::String(text) => text.clone(),
                Json::Null => "—".to_string(),
                Json::Bool(flag) => {
                    if *flag {
                        "是".to_string()
                    } else {
                        "否".to_string()
                    }
                }
                Json::Number(number) => number.to_string(),
                other => serde_json::to_string(other).unwrap_or_default(),
            };
            if matches!(value, Json::Object(_) | Json::Array(_)) {
                out.full = serde_json::to_string_pretty(value).ok();
            }
        }
    }

    if !spec.tones.is_empty() {
        let metric = out.percent.or(out.number);
        if let Some(metric) = metric {
            for tone in &spec.tones {
                if metric >= tone.gte {
                    out.tone = Some(tone.tone.clone());
                }
            }
        }
    }
    out
}

fn suffix_text(spec: &FieldSpec) -> String {
    let mut text = spec.suffix.clone().unwrap_or_default();
    if let Some(unit) = &spec.unit {
        text.push(' ');
        text.push_str(unit);
    }
    text
}

/// 把「较上一次成功」的变化拼到值后面。`used_of_limit` 比百分比，其它比原始数值。
///
/// 百分比被拆成独立字段时（详情里的 `39.62%`），箭头挂在百分比上，读起来更顺：
/// `39.62% ▲ +0.09%` + 次要小字 `79.24M / 200M`。
fn apply_compare(spec: &FieldSpec, rendered: &mut Rendered, previous_value: Option<&Json>) {
    if !spec.compare {
        return;
    }
    let Some(current) = rendered.percent.or(rendered.number) else {
        return;
    };
    let Some(previous) = previous_value.and_then(|value| numeric_of(spec, value)) else {
        return;
    };
    let suffix = if previous.abs() > f64::EPSILON {
        let delta = (current - previous) / previous * 100.0;
        let arrow = if delta > 0.0 {
            "▲"
        } else if delta < 0.0 {
            "▼"
        } else {
            "＝"
        };
        format!(" {arrow} {delta:+.2}%")
    } else if current > 0.0 {
        " ▲ 新增".to_string()
    } else {
        return;
    };
    match rendered.percent_text.take() {
        Some(text) => rendered.percent_text = Some(format!("{text}{suffix}")),
        None => rendered.text = format!("{}{suffix}", rendered.text),
    }
}

fn numeric_of(spec: &FieldSpec, value: &Json) -> Option<f64> {
    match spec.format.as_str() {
        "used_of_limit" => {
            let used = value.get("used").and_then(as_number)?;
            let limit = value.get("limit").and_then(as_number)?;
            if limit <= 0.0 {
                return None;
            }
            Some(used / limit * 100.0)
        }
        "percent" => {
            let number = as_number(value)?;
            Some(if spec.scale.as_deref() == Some("percent") {
                number
            } else {
                number * 100.0
            })
        }
        _ => as_number(value),
    }
}

/// 取某个路径上的数值（趋势/对比用）。`used_of_limit` 取百分比。
pub fn numeric_at(body: &str, path: &str, format: &str, scale: Option<&str>) -> Option<f64> {
    let root: Json = serde_json::from_str(body).ok()?;
    let value = lookup(&root, path).ok().flatten()?;
    match format {
        "used_of_limit" => {
            let used = value.get("used").and_then(as_number)?;
            let limit = value.get("limit").and_then(as_number)?;
            if limit <= 0.0 {
                None
            } else {
                Some(used / limit * 100.0)
            }
        }
        "percent" => {
            let number = as_number(value)?;
            Some(if scale == Some("percent") {
                number
            } else {
                number * 100.0
            })
        }
        _ => as_number(value),
    }
}

// ---------------------------------------------------------------------------
// 块渲染
// ---------------------------------------------------------------------------

fn render_block(
    block: &Block,
    root: &Json,
    trend: &[(i64, f64)],
    ctx: &mut RenderCtx<'_>,
) -> Option<ResolvedBlock> {
    // 静默降级：字段取不到值、表格没有行、趋势点不够时，直接不返回这个块。
    // 界面上不会出现「缺少某数据 / 路径不存在」这类提示。
    match block {
        Block::Kpi { title, fields } => {
            let mut items = render_items(fields, root, ctx, RenderMode::Detail);
            // 取不到值的指标直接不显示，不提示。
            items.retain(|item| !item.text.trim().is_empty() && item.text != "—");
            if items.is_empty() {
                return None;
            }
            Some(ResolvedBlock {
                kind: "kpi".to_string(),
                title: title.clone(),
                body: json!({ "items": items }),
            })
        }
        Block::Fields { title, auto, fields } => {
            let items = if *auto {
                auto_fields(root, 8)
                    .into_iter()
                    .map(|spec| render_item(&spec, root, ctx, RenderMode::Detail))
                    .collect()
            } else {
                render_items(fields, root, ctx, RenderMode::Detail)
            };
            // 取不到值的键值对直接不显示，不提示。
            let mut items = items;
            items.retain(|item| !item.text.trim().is_empty() && item.text != "—");
            if items.is_empty() {
                return None;
            }
            Some(ResolvedBlock {
                kind: "fields".to_string(),
                title: title.clone(),
                body: json!({ "items": items }),
            })
        }
        Block::Table {
            title,
            path,
            columns,
            auto_columns,
            max_rows,
            empty_text,
        } => {
            let rows_value = lookup(root, path).ok().flatten();
            let Some(Json::Array(items)) = rows_value else {
                return None;
            };
            let models = ctx.models.clone();
            let filtered = filter_rows(items, &models);
            let effective: Vec<&Json> = if filtered.is_empty() && !items.is_empty() {
                items.iter().collect()
            } else {
                filtered
            };
            let specs: Vec<FieldSpec> = if *auto_columns || columns.is_empty() {
                effective
                    .first()
                    .map(|row| auto_columns_for(row))
                    .unwrap_or_default()
            } else {
                columns.clone()
            };
            if specs.is_empty() {
                return None;
            }
            // 表格里的 compare：按行的 model 名去上一次响应里找同一行，再比同一列。
            let previous_rows: Vec<&Json> = {
                let previous_root = ctx.previous;
                previous_root
                    .and_then(|root| lookup(root, path).ok().flatten())
                    .and_then(|value| value.as_array())
                    .map(|items| items.iter().collect())
                    .unwrap_or_default()
            };
            let mut rows = Vec::new();
            for item in effective.iter().take(*max_rows) {
                let identity = item.get("model").and_then(Json::as_str);
                let previous_row = identity.and_then(|name| {
                    previous_rows
                        .iter()
                        .copied()
                        .find(|row| row.get("model").and_then(Json::as_str) == Some(name))
                });
                let mut cells = Vec::new();
                for spec in &specs {
                    let value = lookup(item, &spec.path).ok().flatten();
                    let mut rendered = render_value(spec, value, ctx.opts, RenderMode::Detail);
                    let previous_value =
                        previous_row.and_then(|row| lookup(row, &spec.path).ok().flatten());
                    apply_compare(spec, &mut rendered, previous_value);
                    let sub = render_sub(spec, item, ctx.opts);
                    cells.push(json!({
                        "text": rendered.text,
                        "full": rendered.full,
                        "percent": rendered.percent,
                        "percentText": rendered.percent_text,
                        "tone": rendered.tone,
                        "sub": sub,
                    }));
                }
                rows.push(Json::Array(cells));
            }
            if rows.is_empty() {
                return None;
            }
            let column_labels: Vec<String> = specs.iter().map(|spec| spec.label.clone()).collect();
            Some(ResolvedBlock {
                kind: "table".to_string(),
                title: title.clone(),
                body: json!({
                    "columns": column_labels,
                    "rows": rows,
                    "emptyText": empty_text.clone().unwrap_or_else(|| "没有数据".to_string()),
                }),
            })
        }
        Block::Status { title, label, field } => {
            let item = render_item(field, root, ctx, RenderMode::Detail);
            if item.text.trim().is_empty() || item.text == "—" {
                return None;
            }
            Some(ResolvedBlock {
                kind: "status".to_string(),
                title: title.clone(),
                body: json!({ "label": label, "item": item }),
            })
        }
        Block::Trend { title, field, limit } => {
            let mut points: Vec<(i64, f64)> = trend
                .iter()
                .copied()
                .filter(|(_, value)| value.is_finite())
                .collect();
            points.sort_by_key(|(at, _)| *at);
            if points.len() > *limit {
                points = points.split_off(points.len() - *limit);
            }
            // 数据点不够画线：整块不显示，也不提示"统计中"。
            if points.len() < 2 {
                return None;
            }
            let min = points.iter().map(|(_, value)| *value).fold(f64::INFINITY, f64::min);
            let max = points.iter().map(|(_, value)| *value).fold(f64::NEG_INFINITY, f64::max);
            let span = if max - min > f64::EPSILON { max - min } else { 1.0 };
            let first_at = points.first().map(|(at, _)| *at).unwrap_or(0);
            let last_at = points.last().map(|(at, _)| *at).unwrap_or(0);
            let time_span = if last_at - first_at > 0 { (last_at - first_at) as f64 } else { 1.0 };
            let series: Vec<Json> = points
                .iter()
                .map(|(at, value)| {
                    json!({
                        "t": at,
                        "v": value,
                        "x": ((at - first_at) as f64 / time_span).clamp(0.0, 1.0),
                        "y": ((value - min) / span).clamp(0.0, 1.0),
                    })
                })
                .collect();
            Some(ResolvedBlock {
                kind: "trend".to_string(),
                title: title.clone(),
                body: json!({
                    "label": field.label,
                    "unit": field.unit,
                    "points": series,
                    "min": if min.is_finite() { Some(min) } else { None },
                    "max": if max.is_finite() { Some(max) } else { None },
                }),
            })
        }
        Block::Text { title, content, path } => {
            let text = match (content, path) {
                (Some(content), _) => content.clone(),
                (None, Some(path)) => match lookup(root, path) {
                    Ok(Some(Json::String(text))) => text.clone(),
                    Ok(Some(other)) => other.to_string(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            if text.trim().is_empty() || text == "—" {
                return None;
            }
            Some(ResolvedBlock {
                kind: "text".to_string(),
                title: title.clone(),
                body: json!({ "text": text }),
            })
        }
    }
}

fn filter_rows<'a>(items: &'a [Json], models: &[String]) -> Vec<&'a Json> {
    if models.is_empty() {
        return items.iter().collect();
    }
    let matched: Vec<&Json> = items
        .iter()
        .filter(|item| {
            item.get("model")
                .and_then(Json::as_str)
                .map(|name| models.iter().any(|wanted| wanted == name))
                .unwrap_or(false)
        })
        .collect();
    if matched.is_empty() {
        // 模板里写的模型在响应里一个都没有：静默显示全部，不提示。
        return items.iter().collect();
    }
    matched
}
fn auto_fields(root: &Json, limit: usize) -> Vec<FieldSpec> {
    let Json::Object(map) = root else {
        return Vec::new();
    };
    map.iter()
        .filter(|(_, value)| is_scalar(value))
        .take(limit)
        .map(|(key, value)| {
            let mut spec = FieldSpec::new(key);
            spec.label = key.clone();
            spec.format = match value {
                Json::Number(_) => "number".to_string(),
                Json::Bool(_) => "bool".to_string(),
                _ => "text".to_string(),
            };
            spec
        })
        .collect()
}

fn auto_columns_for(row: &Json) -> Vec<FieldSpec> {
    let Json::Object(map) = row else {
        return Vec::new();
    };
    map.iter()
        .filter(|(_, value)| is_scalar(value))
        .take(6)
        .map(|(key, value)| {
            let mut spec = FieldSpec::new(key);
            spec.label = key.clone();
            spec.format = match value {
                Json::Number(_) => "number".to_string(),
                Json::Bool(_) => "bool".to_string(),
                _ => "text".to_string(),
            };
            spec
        })
        .collect()
}

fn auto_blocks(root: &Json, ctx: &mut RenderCtx<'_>) -> Vec<ResolvedBlock> {
    match root {
        Json::Array(items) => {
            let specs = items.first().map(auto_columns_for).unwrap_or_default();
            let mut rows = Vec::new();
            for item in items.iter().take(DEFAULT_TABLE_ROWS) {
                let mut cells = Vec::new();
                for spec in &specs {
                    let rendered = render_value(
                        spec,
                        item.get(spec.path.as_str()),
                        ctx.opts,
                        RenderMode::Detail,
                    );
                    cells.push(json!({
                        "text": rendered.text,
                        "full": rendered.full,
                        "percent": rendered.percent,
                        "percentText": rendered.percent_text,
                        "tone": rendered.tone,
                        "sub": Json::Null,
                    }));
                }
                rows.push(Json::Array(cells));
            }
            vec![ResolvedBlock {
                kind: "table".to_string(),
                title: None,
                body: json!({
                    "columns": specs.iter().map(|spec| spec.label.clone()).collect::<Vec<_>>(),
                    "rows": rows,
                    "emptyText": "没有数据",
                }),
            }]
        }
        Json::Object(_) => {
            let items: Vec<ResolvedItem> = auto_fields(root, 8)
                .into_iter()
                .map(|spec| render_item(&spec, root, ctx, RenderMode::Detail))
                .collect();
            vec![ResolvedBlock {
                kind: "fields".to_string(),
                title: None,
                body: json!({ "items": items }),
            }]
        }
        _ => vec![ResolvedBlock {
            kind: "text".to_string(),
            title: None,
            body: json!({ "text": root.to_string() }),
        }],
    }
}

fn is_scalar(value: &Json) -> bool {
    matches!(
        value,
        Json::String(_) | Json::Number(_) | Json::Bool(_) | Json::Null
    )
}

// ---------------------------------------------------------------------------
// 格式化工具
// ---------------------------------------------------------------------------

fn as_number(value: &Json) -> Option<f64> {
    match value {
        Json::Number(number) => number.as_f64(),
        Json::String(text) => {
            let cleaned: String = text.chars().filter(|c| *c != ',' && *c != ' ').collect();
            cleaned.parse::<f64>().ok()
        }
        _ => None,
    }
}

fn scalar_key(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        Json::Number(number) => number.to_string(),
        Json::Bool(flag) => flag.to_string(),
        Json::Null => "null".to_string(),
        other => other.to_string(),
    }
}

/// `3623988` → `3.62M`；小于 1000 用整数千分位。
fn token_text(value: f64) -> String {
    let abs = value.abs();
    let (divisor, suffix) = if abs >= 1_000_000_000.0 {
        (1_000_000_000.0, "B")
    } else if abs >= 1_000_000.0 {
        (1_000_000.0, "M")
    } else if abs >= 1_000.0 {
        (1_000.0, "K")
    } else {
        return thousands(value, 0);
    };
    let scaled = value / divisor;
    let text = format!("{scaled:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    format!("{text}{suffix}")
}

/// 把 `tokenUnit` 归一成内部枚举值；未知取值返回 None（沿用默认英文单位）。
fn canonical_token_unit(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "zh" | "cn" | "auto" => Some("zh"),
        "ge" | "个" => Some("ge"),
        "qian" | "k" | "千" => Some("qian"),
        "wan" | "万" => Some("wan"),
        "qianwan" | "千万" => Some("qianwan"),
        "yi" | "亿" => Some("yi"),
        _ => None,
    }
}

/// 按字段的 `tokenUnit` 选单位体系。
///
/// - 不写 / 未知值：英文 `K / M / B`（向后兼容）
/// - `zh` / `cn`：自动中文化（≥1 亿用亿、≥1 万用万、更小用整数）
/// - `ge`/`个`：原始整数（千分位，不缩写）
/// - `qian`/`千`、`wan`/`万`、`qianwan`/`千万`、`yi`/`亿`：固定单位
fn token_text_with(unit: Option<&str>, value: f64) -> String {
    match unit {
        Some("ge") => thousands(value, 0),
        Some("qian") => unit_text(value, 1_000.0, "千"),
        Some("wan") => unit_text(value, 10_000.0, "万"),
        Some("qianwan") => unit_text(value, 10_000_000.0, "千万"),
        Some("yi") => unit_text(value, 100_000_000.0, "亿"),
        Some("zh") => token_text_zh(value),
        _ => token_text(value),
    }
}

/// 中文自动单位：按数量级依次用 亿 / 千万 / 万 / 千，再小就直接显示整数。
///
/// 例：`3.12亿`、`8.38千万`、`7164万`、`3.62千`、`123`。
fn token_text_zh(value: f64) -> String {
    let abs = value.abs();
    if abs >= 100_000_000.0 {
        unit_text(value, 100_000_000.0, "亿")
    } else if abs >= 10_000_000.0 {
        unit_text(value, 10_000_000.0, "千万")
    } else if abs >= 10_000.0 {
        unit_text(value, 10_000.0, "万")
    } else if abs >= 1_000.0 {
        unit_text(value, 1_000.0, "千")
    } else {
        thousands(value, 0)
    }
}

/// 按固定单位缩写：保留 2 位小数、去掉尾随 0（中文单位不加千分位，按习惯写 `7164万`）。
fn unit_text(value: f64, divisor: f64, suffix: &str) -> String {
    if divisor <= 0.0 {
        return thousands(value, 0);
    }
    let scaled = value / divisor;
    let text = format!("{scaled:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    format!("{text}{suffix}")
}
fn int_text(value: f64) -> String {
    thousands(value, 0)
}

fn thousands(value: f64, precision: usize) -> String {
    let negative = value < 0.0;
    let text = format!("{:.*}", precision, value.abs());
    let (integer, fraction) = match text.split_once('.') {
        Some((integer, fraction)) => (integer.to_string(), Some(fraction.to_string())),
        None => (text, None),
    };
    let mut grouped = String::new();
    for (index, ch) in integer.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let grouped: String = grouped.chars().rev().collect();
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(&grouped);
    if let Some(fraction) = fraction {
        out.push('.');
        out.push_str(&fraction);
    }
    out
}

fn duration_text(ms: f64) -> String {
    if ms < 1000.0 {
        return format!("{} ms", ms.round() as i64);
    }
    let seconds = ms / 1000.0;
    if seconds < 60.0 {
        return format!("{seconds:.1} 秒");
    }
    let minutes = (seconds / 60.0).floor();
    let rest_seconds = (seconds - minutes * 60.0).round() as i64;
    if minutes < 60.0 {
        return if rest_seconds > 0 {
            format!("{} 分 {} 秒", minutes as i64, rest_seconds)
        } else {
            format!("{} 分", minutes as i64)
        };
    }
    let hours = (minutes / 60.0).floor();
    let rest_minutes = (minutes - hours * 60.0).round() as i64;
    if rest_minutes > 0 {
        format!("{} 小时 {} 分", hours as i64, rest_minutes)
    } else {
        format!("{} 小时", hours as i64)
    }
}

fn bytes_text(value: f64) -> String {
    let abs = value.abs();
    let (divisor, suffix) = if abs >= 1024.0 * 1024.0 * 1024.0 {
        (1024.0 * 1024.0 * 1024.0, "GB")
    } else if abs >= 1024.0 * 1024.0 {
        (1024.0 * 1024.0, "MB")
    } else if abs >= 1024.0 {
        (1024.0, "KB")
    } else {
        return format!("{} B", value.round() as i64);
    };
    let text = format!("{:.1}", value / divisor);
    let text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    format!("{text} {suffix}")
}

fn parse_time(value: &Json, input: Option<&str>) -> Option<i64> {
    match value {
        Json::Number(number) => {
            let raw = number.as_f64()?;
            Some(match input {
                Some("unix_s") => raw * 1000.0,
                Some("unix_ms") => raw,
                _ => {
                    if raw.abs() < 1e11 {
                        raw * 1000.0
                    } else {
                        raw
                    }
                }
            } as i64)
        }
        Json::String(text) => {
            let text = text.trim();
            if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
                return Some(parsed.timestamp_millis());
            }
            if let Ok(seconds) = text.parse::<i64>() {
                return Some(match input {
                    Some("unix_s") => seconds * 1000,
                    Some("unix_ms") => seconds,
                    _ => {
                        if seconds.abs() < 100_000_000_000 {
                            seconds * 1000
                        } else {
                            seconds
                        }
                    }
                });
            }
            None
        }
        _ => None,
    }
}

fn offset_of(minutes: i32) -> FixedOffset {
    // 时区偏移来自调用方/测试，极端值也不能让乘法溢出或构造失败。
    let seconds = minutes.saturating_mul(60).clamp(-86_399, 86_399);
    FixedOffset::east_opt(seconds).unwrap_or_else(|| FixedOffset::east_opt(0).expect("utc"))
}

fn to_local(ms: i64, minutes: i32) -> Option<DateTime<FixedOffset>> {
    let utc = DateTime::from_timestamp_millis(ms)?;
    Some(utc.with_timezone(&offset_of(minutes)))
}

fn fmt_clock(ms: i64, minutes: i32) -> String {
    to_local(ms, minutes)
        .map(|value| value.format("%H:%M").to_string())
        .unwrap_or_else(|| "—".to_string())
}

/// 今天 / 明天 / 月-日 / 年-月-日，具体到分钟。
fn fmt_datetime(ms: i64, now_ms: i64, minutes: i32) -> String {
    let Some(value) = to_local(ms, minutes) else {
        return "—".to_string();
    };
    let reference = to_local(if now_ms > 0 { now_ms } else { ms }, minutes);
    let mut prefix = None;
    if let Some(reference) = reference {
        let today = reference.date_naive();
        let target = value.date_naive();
        if target == today {
            prefix = Some("今天");
        } else if today.succ_opt() == Some(target) {
            prefix = Some("明天");
        } else if today.pred_opt() == Some(target) {
            prefix = Some("昨天");
        }
    }
    if let Some(prefix) = prefix {
        return format!("{prefix} {}", value.format("%H:%M"));
    }
    let reference_year = reference.map(|item| item.year()).unwrap_or(0);
    if value.year() == reference_year {
        value.format("%m-%d %H:%M").to_string()
    } else {
        value.format("%Y-%m-%d %H:%M").to_string()
    }
}

fn fmt_absolute(ms: i64, minutes: i32) -> String {
    to_local(ms, minutes)
        .map(|value| value.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "—".to_string())
}

/// 当前本机时区偏移（分钟），给 API 层用。
pub fn local_offset_minutes() -> i32 {
    Local::now().offset().local_minus_utc() / 60
}

// ---------------------------------------------------------------------------
// 自动推断
// ---------------------------------------------------------------------------

/// 根据一份响应正文推断模板草稿（对象 → 字段表，数组 → 表格）。
pub fn infer_template(body: &str) -> Option<String> {
    let root: Json = serde_json::from_str(body).ok()?;
    let template = match &root {
        Json::Array(_) => json!({
            "version": TEMPLATE_VERSION,
            "name": "自动推断",
            "blocks": [{ "type": "table", "path": "$", "autoColumns": true, "maxRows": DEFAULT_TABLE_ROWS }],
        }),
        Json::Object(_) => json!({
            "version": TEMPLATE_VERSION,
            "name": "自动推断",
            "blocks": [{ "type": "fields", "auto": true }],
        }),
        _ => json!({
            "version": TEMPLATE_VERSION,
            "name": "自动推断",
            "blocks": [{ "type": "text", "path": "$" }],
        }),
    };
    serde_json::to_string_pretty(&template).ok()
}

// ---------------------------------------------------------------------------
// 内置模板
// ---------------------------------------------------------------------------

pub const BUILTIN_AUTO_ID: &str = "builtin_auto";
pub const BUILTIN_FIELDS_ID: &str = "builtin_fields";
pub const BUILTIN_TABLE_ID: &str = "builtin_table";

/// 内置模板的内容版本。
///
/// 版本不一致时，启动会**先清掉旧的内置模板，再写入当前这一组**（自建模板永远保留）。
/// 改内置模板内容就要 +1。
///
/// 注意：内置模板只放**通用**的几份（自动推断 / 键值 / 表格）。
/// 「璇玑额度」这类具体接口的模板不内置，由用户自己填（表单里有一键示例）。
pub const BUILTIN_TEMPLATE_REVISION: i64 = 4;

/// 随程序分发的通用内置模板（id, 名称, 模板 JSON）。
pub fn builtin_templates() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        (
            BUILTIN_AUTO_ID,
            "自动推断",
            r#"{"version":1,"auto":true}"#,
        ),
        (
            BUILTIN_FIELDS_ID,
            "键值列表",
            r#"{"version":1,"name":"键值列表","blocks":[{"type":"fields","auto":true}]}"#,
        ),
        (
            BUILTIN_TABLE_ID,
            "数据表格",
            r#"{"version":1,"name":"数据表格","blocks":[{"type":"table","path":"$","autoColumns":true,"maxRows":20}]}"#,
        ),
    ]
}

