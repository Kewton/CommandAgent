use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::tools::profile_tools::schema::SizeDetail;
use crate::tools::profile_tools::schema::validate::{TypeMismatch, UnionVariants};

pub(crate) mod tool_history;

pub const SESSION_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

impl ToolCall {
    pub fn new(name: impl Into<String>, arguments: Value) -> Self {
        Self {
            id: Uuid::now_v7().to_string(),
            name: name.into(),
            arguments,
        }
    }
}

/// The unit a host-measured size refusal reports (Issue #1098).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SizeUnit {
    Elements,
    Levels,
    Bytes,
}

impl SizeUnit {
    pub(crate) fn of(unit: &str) -> Self {
        match unit {
            "levels" => Self::Levels,
            "bytes" => Self::Bytes,
            _ => Self::Elements,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Elements => "elements",
            Self::Levels => "levels",
            Self::Bytes => "bytes",
        }
    }
}

/// The count, limit, unit and floor flag the validator measured, carried on the
/// tool message as typed data apart from the content the scrub sees (Issue #1098).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredSize {
    #[serde(rename = "count")]
    pub(crate) measured: usize,
    #[serde(rename = "max")]
    pub(crate) limit: usize,
    #[serde(rename = "unit")]
    pub(crate) unit: SizeUnit,
    #[serde(rename = "floor")]
    pub(crate) at_least: bool,
}

impl MeasuredSize {
    pub(crate) fn from_detail(detail: SizeDetail) -> Self {
        Self {
            measured: detail.measured,
            limit: detail.limit,
            unit: SizeUnit::of(detail.unit),
            at_least: detail.at_least,
        }
    }

    pub(crate) fn to_detail(self) -> SizeDetail {
        SizeDetail {
            measured: self.measured,
            limit: self.limit,
            unit: self.unit.as_str(),
            at_least: self.at_least,
        }
    }
}

/// One violation of a schema refusal, carried from the validator that made it to
/// the tool message and the send-time assembly (Issue #1129). `size` is the typed
/// count, limit, unit and floor flag; `path` is bounded data the model supplied.
/// `types` is the expected and measured type of a `wrong_type` violation
/// (Issue #1222): memory only, never the wire or the saved session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RefusalViolationWire", into = "RefusalViolationWire")]
pub struct RefusalViolation {
    pub(crate) code: String,
    pub(crate) path: String,
    pub(crate) size: Option<MeasuredSize>,
    /// The closed type names a `wrong_type` violation measured, never a value.
    pub(crate) types: Option<TypeMismatch>,
    /// The allowed variants a `union_no_match` violation measured from the
    /// compiled schema (Issue #1234): memory only, never the wire or the saved
    /// session, and never the refusal JSON or the event's reason.
    pub(crate) union: Option<UnionVariants>,
    /// The path was cut at the path bound when this refusal was made, so the full
    /// text it came from is no longer known (Issue #1129 review). The send-time
    /// assembly treats it as unverifiable.
    pub(crate) path_truncated: bool,
}

impl RefusalViolation {
    #[cfg(test)]
    pub(crate) fn new(code: &str, path: String, size: Option<MeasuredSize>) -> Self {
        Self::with_types(code, path, size, false, None)
    }

    /// A violation that also carries the closed type names a `wrong_type` check
    /// measured (Issue #1222). The types live only here in memory.
    pub(crate) fn with_types(
        code: &str,
        path: String,
        size: Option<MeasuredSize>,
        path_truncated: bool,
        types: Option<TypeMismatch>,
    ) -> Self {
        Self {
            code: code.to_string(),
            path,
            size,
            types,
            union: None,
            path_truncated,
        }
    }

    /// A violation that also carries the allowed variants a `union_no_match`
    /// check read from the compiled schema (Issue #1234), memory only.
    pub(crate) fn with_union(
        code: &str,
        path: String,
        size: Option<MeasuredSize>,
        path_truncated: bool,
        union: Option<UnionVariants>,
    ) -> Self {
        Self {
            code: code.to_string(),
            path,
            size,
            types: None,
            union,
            path_truncated,
        }
    }

    pub(crate) fn detail(&self) -> Option<SizeDetail> {
        self.size.map(MeasuredSize::to_detail)
    }
}

/// The typed refusal a schema tool handed back: its stage and, in order, each
/// violation's code, bounded path and typed size (Issue #1129). It is the only
/// thing the send-time assembly reads, so a registered value in the masked body
/// cannot erase the numbers. It is saved as a tuple of values so the saved file
/// carries none of the structural keys a registered value could equal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RefusalDiagnosticWire", into = "RefusalDiagnosticWire")]
pub struct RefusalDiagnostic {
    pub(crate) stage: String,
    pub(crate) violations: Vec<RefusalViolation>,
}

impl RefusalDiagnostic {
    pub(crate) fn new(stage: &str, violations: Vec<RefusalViolation>) -> Self {
        Self {
            stage: stage.to_string(),
            violations,
        }
    }

    pub(crate) fn sizes(&self) -> Vec<Option<SizeDetail>> {
        self.violations
            .iter()
            .map(RefusalViolation::detail)
            .collect()
    }

    /// Whether any violation carries a typed size to put back after the scrub.
    pub(crate) fn has_size(&self) -> bool {
        self.violations
            .iter()
            .any(|violation| violation.size.is_some())
    }

    /// The refusal JSON, in the order and shape `validate::render` writes, so a
    /// rebuild from this data is byte-identical when nothing was scrubbed.
    pub(crate) fn render(&self) -> String {
        let violations = self
            .violations
            .iter()
            .map(|violation| match violation.detail() {
                Some(detail) => serde_json::json!({
                    "path": violation.path,
                    "code": violation.code,
                    "detail": detail.phrase(),
                    "size": detail.data(),
                }),
                None => serde_json::json!({"path": violation.path, "code": violation.code}),
            })
            .collect::<Vec<_>>();
        serde_json::json!({"stage": self.stage, "violations": violations}).to_string()
    }
}

impl std::fmt::Display for RefusalDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "profile_tool_refused: schema_violation: {}",
            self.render()
        )
    }
}

impl std::error::Error for RefusalDiagnostic {}

/// The saved form of a violation. The current form carries the path-truncation
/// flag as a fourth element; the legacy form, written by the first revision of
/// this field, has three. A legacy path cannot be checked for a cut, so it is
/// treated as truncated (Issue #1129 review).
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum RefusalViolationWire {
    WithPathState((String, String, Option<MeasuredSize>, bool)),
    Legacy((String, String, Option<MeasuredSize>)),
}

impl From<RefusalViolationWire> for RefusalViolation {
    fn from(wire: RefusalViolationWire) -> Self {
        match wire {
            RefusalViolationWire::WithPathState((code, path, size, path_truncated)) => Self {
                code,
                path,
                size,
                types: None,
                union: None,
                path_truncated,
            },
            RefusalViolationWire::Legacy((code, path, size)) => Self {
                code,
                path,
                size,
                types: None,
                union: None,
                path_truncated: true,
            },
        }
    }
}

impl From<RefusalViolation> for RefusalViolationWire {
    fn from(value: RefusalViolation) -> Self {
        Self::WithPathState((value.code, value.path, value.size, value.path_truncated))
    }
}

#[derive(Serialize, Deserialize)]
struct RefusalDiagnosticWire(String, Vec<RefusalViolationWire>);

impl From<RefusalDiagnosticWire> for RefusalDiagnostic {
    fn from(wire: RefusalDiagnosticWire) -> Self {
        Self {
            stage: wire.0,
            violations: wire.1.into_iter().map(RefusalViolation::from).collect(),
        }
    }
}

impl From<RefusalDiagnostic> for RefusalDiagnosticWire {
    fn from(value: RefusalDiagnostic) -> Self {
        Self(
            value.stage,
            value
                .violations
                .into_iter()
                .map(RefusalViolationWire::from)
                .collect(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    /// The validator's typed sizes, aligned with the refusal's violations. An
    /// ordinary output or a model message never has one (Issue #1098). A legacy
    /// session can carry only this; it is not trusted to re-inject numbers
    /// without the refusal below (Issue #1129).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub measured_sizes: Vec<Option<MeasuredSize>>,
    /// The typed refusal this tool message answered, built only from the host's
    /// own refusal result (Issue #1129). It is the send-time assembly's only
    /// source, so a registered marker or structural value cannot erase its
    /// numbers. An ordinary output never has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<RefusalDiagnostic>,
    /// The provider's own reasoning blocks for this assistant message, kept
    /// opaque and replayed unchanged on every later request (Issue #1103).
    /// Empty unless replay is enabled and this client carried one. It is
    /// skipped by serde, so it is absent from the session file and the run
    /// trace, and it is never rendered as content. Only an assistant message
    /// of a compatible Chat Completions reply ever holds one.
    #[serde(skip)]
    pub reasoning: crate::providers::reasoning_replay::ReasoningCarry,
    /// How many reasoning blocks this message had when its session was loaded
    /// but the text could not be saved (Issue #1103). Recorded as a count only;
    /// such a block cannot be replayed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reasoning_unsaved_blocks: usize,
}

impl ConversationMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self::new("system", content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::new("user", content)
    }

    /// The plain assistant message: the reply's text and its calls, and no
    /// reasoning. Reasoning is never taken from anywhere implicit here, so an
    /// unrelated message — even one with the same content and the same call id
    /// as a reply — stays empty. Only the site that stores a reply attaches its
    /// carry, explicitly, through [`Self::assistant_with_reasoning`]
    /// (Issue #1103 (1)).
    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self::assistant_with_reasoning(content, tool_calls, Default::default())
    }

    /// The assistant message of a reply, carrying that reply's own reasoning
    /// blocks so every later request replays them unchanged on this message
    /// (Issue #1103). The carry is handed straight here from the reply that
    /// produced it, so no other turn or client can ever receive it. A caller
    /// that has no carry uses [`Self::assistant`], which is this with none.
    pub fn assistant_with_reasoning(
        content: impl Into<String>,
        tool_calls: Vec<ToolCall>,
        reasoning: crate::providers::reasoning_replay::ReasoningCarry,
    ) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.into(),
            name: None,
            tool_call_id: None,
            tool_calls,
            measured_sizes: Vec::new(),
            refusal: None,
            reasoning,
            reasoning_unsaved_blocks: 0,
        }
    }

    pub fn tool(name: impl Into<String>, content: impl Into<String>) -> Self {
        Self::tool_result(name, None::<String>, content)
    }

    pub fn tool_result(
        name: impl Into<String>,
        tool_call_id: Option<impl Into<String>>,
        content: impl Into<String>,
    ) -> Self {
        let name = name.into();
        let content = tool_history::history_content(Some(&name), &content.into());
        Self {
            role: "tool".to_string(),
            content,
            name: Some(name),
            tool_call_id: tool_call_id.map(Into::into),
            tool_calls: Vec::new(),
            measured_sizes: Vec::new(),
            refusal: None,
            reasoning: Default::default(),
            reasoning_unsaved_blocks: 0,
        }
    }

    /// The tool message of a refusal the host itself made (Issue #1129). Only this
    /// constructor takes the typed refusal, and only from the refusal result; an
    /// ordinary tool output never does. The numbers are stripped from the stored
    /// text before its scrub and rebuilt from the typed data at send time.
    pub fn tool_refusal(
        name: impl Into<String>,
        tool_call_id: Option<impl Into<String>>,
        content: impl Into<String>,
        refusal: RefusalDiagnostic,
    ) -> Self {
        let name = name.into();
        let sizes = refusal.sizes();
        let stripped =
            crate::tools::profile_tools::schema::validate::strip_sizes(&content.into(), &sizes);
        let content = tool_history::history_content(Some(&name), &stripped);
        // A refusal with no typed size keeps the field empty, so the message and
        // its trace keep the shape they had before the typed refusal existed.
        let measured_sizes = if sizes.iter().any(Option::is_some) {
            sizes
                .into_iter()
                .map(|size| size.map(MeasuredSize::from_detail))
                .collect()
        } else {
            Vec::new()
        };
        Self {
            role: "tool".to_string(),
            content,
            name: Some(name),
            tool_call_id: tool_call_id.map(Into::into),
            tool_calls: Vec::new(),
            measured_sizes,
            refusal: Some(refusal),
            reasoning: Default::default(),
            reasoning_unsaved_blocks: 0,
        }
    }

    fn new(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_string(),
            content: content.into(),
            name: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
            measured_sizes: Vec::new(),
            refusal: None,
            reasoning: Default::default(),
            reasoning_unsaved_blocks: 0,
        }
    }
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    #[serde(default = "default_session_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub messages: Vec<ConversationMessage>,
    #[serde(default)]
    pub native_tools_disabled: bool,
}

impl SessionSnapshot {
    pub fn new() -> Self {
        Self {
            schema_version: SESSION_SCHEMA_VERSION,
            id: Uuid::now_v7().to_string(),
            messages: Vec::new(),
            native_tools_disabled: false,
        }
    }
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
pub struct SessionStore {
    root: PathBuf,
    legacy_root: Option<PathBuf>,
}

impl SessionStore {
    pub fn new(root: PathBuf) -> Self {
        let legacy_root = (root == crate::runtime_paths::default_state_dir())
            .then(crate::runtime_paths::legacy_state_dir);
        Self { root, legacy_root }
    }

    pub fn load_or_create(&self, resume: Option<&str>) -> anyhow::Result<SessionSnapshot> {
        match resume {
            Some(id) => self.load(id),
            None => Ok(SessionSnapshot::new()),
        }
    }

    pub fn load(&self, id: &str) -> anyhow::Result<SessionSnapshot> {
        validate_resume_id(id)?;
        let primary = self.session_file(id);
        let text = match std::fs::read_to_string(&primary) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(legacy_root) = self.legacy_root.as_deref() else {
                    return Err(error)
                        .with_context(|| format!("failed to read session {}", primary.display()));
                };
                let legacy = session_file(legacy_root, id);
                std::fs::read_to_string(&legacy)
                    .with_context(|| format!("failed to read session {}", legacy.display()))?
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to read session {}", primary.display()));
            }
        };
        let value: Value = serde_json::from_str(&text).context("failed to parse session")?;
        validate_session_schema_version(&value)?;
        serde_json::from_value(value).context("failed to parse session")
    }

    pub fn save(&self, session: &SessionSnapshot) -> anyhow::Result<PathBuf> {
        validate_resume_id(&session.id)?;
        let dir = self.session_dir(&session.id);
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create session dir {}", dir.display()))?;
        let path = dir.join("session.json");
        let session = scrubbed_session(session);
        let text = serde_json::to_string_pretty(&session)?;
        atomic_write_session(&dir, &path, text.as_bytes())?;
        Ok(path)
    }

    fn session_dir(&self, id: &str) -> PathBuf {
        self.root.join("sessions").join(id)
    }

    fn session_file(&self, id: &str) -> PathBuf {
        session_file(&self.root, id)
    }
}

fn session_file(root: &Path, id: &str) -> PathBuf {
    root.join("sessions").join(id).join("session.json")
}

/// Scrub every stored message and tool-call field with the active run scope so
/// a registered secret never reaches `session.json`.
///
/// Issue #1103: a message's replayed reasoning blocks are never saved. Their
/// text is opaque provider state and a resumed run cannot replay it faithfully,
/// so only their count survives (as `reasoning_unsaved_blocks`), while the
/// carry itself is emptied.
fn scrubbed_session(session: &SessionSnapshot) -> SessionSnapshot {
    let mut scrubbed = session.clone();
    for message in &mut scrubbed.messages {
        // The count a session keeps is its blocks plus any it already carried as
        // unsaved, so a message written from one loaded from disk keeps its
        // count rather than resetting it (Issue #1103 (3)).
        let now = message.reasoning.shape.as_ref().map_or(
            0,
            crate::providers::reasoning_replay::ReasoningShape::blocks,
        );
        message.reasoning_unsaved_blocks = message.reasoning_unsaved_blocks.saturating_add(now);
        message.reasoning = Default::default();
    }
    let Some(context) = crate::sensitive_data::current() else {
        return scrubbed;
    };
    for message in &mut scrubbed.messages {
        // A tool protocol name (`message.name`, `call.name`) is a fixed
        // identifier and is preserved.
        message.content = context.scrub_text(&message.content);
        if let Some(tool_call_id) = message.tool_call_id.as_mut() {
            *tool_call_id = context.scrub_text(tool_call_id);
        }
        // A refusal's path is the model's own text. The numbers beside it are schema
        // limits and counts, so only the free text is scrubbed (Issue #1129).
        if let Some(refusal) = message.refusal.as_mut() {
            for violation in &mut refusal.violations {
                violation.path = context.scrub_text(&violation.path);
            }
        }
        for call in &mut message.tool_calls {
            call.id = context.scrub_text(&call.id);
            context.scrub_value_free(&mut call.arguments);
        }
    }
    scrubbed
}

fn default_session_schema_version() -> u32 {
    SESSION_SCHEMA_VERSION
}

fn validate_session_schema_version(value: &Value) -> anyhow::Result<()> {
    let Some(raw_version) = value.get("schema_version") else {
        return Ok(());
    };
    let Some(version) = raw_version.as_u64() else {
        bail!("unsupported session schema_version: expected integer {SESSION_SCHEMA_VERSION}");
    };
    if version != u64::from(SESSION_SCHEMA_VERSION) {
        bail!("unsupported session schema_version {version}; expected {SESSION_SCHEMA_VERSION}");
    }
    Ok(())
}

fn atomic_write_session(dir: &Path, path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let tmp = dir.join(format!(
        "session.json.tmp-{}-{}",
        std::process::id(),
        Uuid::now_v7()
    ));
    let write_result = (|| -> anyhow::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("failed to create temp session {}", tmp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("failed to write temp session {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to fsync temp session {}", tmp.display()))?;
        drop(file);
        fs::rename(&tmp, path).with_context(|| {
            format!(
                "failed to atomically replace session {} from {}",
                path.display(),
                tmp.display()
            )
        })?;
        fsync_dir(dir)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

fn fsync_dir(dir: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)
            .with_context(|| format!("failed to open session dir {}", dir.display()))?
            .sync_all()
            .with_context(|| format!("failed to fsync session dir {}", dir.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

fn validate_resume_id(id: &str) -> anyhow::Result<()> {
    if id.is_empty()
        || !id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        || id.contains("..")
    {
        bail!("invalid resume id");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_id_cannot_escape_state_root() {
        assert!(validate_resume_id("../x").is_err());
        assert!(validate_resume_id("/tmp/x").is_err());
        assert!(validate_resume_id("abc-123").is_ok());
    }

    /// Issue #1129 review: a refusal saved before the path-state element existed
    /// still loads. Its path cannot be checked for a cut, so it loads as truncated.
    #[test]
    fn a_legacy_typed_refusal_without_the_path_state_still_loads() {
        let json = r#"{"role":"tool","content":"x","name":"T","tool_call_id":"c",
            "tool_calls":[],
            "measured_sizes":[{"count":513,"max":512,"unit":"elements","floor":true}],
            "refusal":["received_native",[["too_many_elements","/",
                {"count":513,"max":512,"unit":"elements","floor":true}]]]}"#;
        let message: ConversationMessage = serde_json::from_str(json).unwrap();
        let refusal = message.refusal.expect("the refusal loads");
        assert_eq!(refusal.stage, "received_native");
        assert!(refusal.violations[0].path_truncated);
        assert_eq!(refusal.violations[0].detail().unwrap().measured, 513);
    }

    /// Issue #1222: the typed names live in memory only. The rendered refusal, the
    /// current four-element wire and the legacy three-element wire carry none, and
    /// both wire forms load without them.
    #[test]
    fn a_typed_violation_keeps_its_types_in_memory_but_never_on_the_wire() {
        use crate::tools::profile_tools::schema::validate::JsonType;

        let types = Some(TypeMismatch {
            expected: JsonType::String,
            got: JsonType::Integer,
        });
        let violation =
            RefusalViolation::with_types("wrong_type", "/mode".to_string(), None, false, types);
        let diagnostic = RefusalDiagnostic::new("received_native", vec![violation.clone()]);
        assert_eq!(
            diagnostic.render(),
            r#"{"stage":"received_native","violations":[{"code":"wrong_type","path":"/mode"}]}"#
        );

        // The current form is four elements and still has no type.
        let wire = serde_json::to_string(&violation).unwrap();
        assert_eq!(wire, r#"["wrong_type","/mode",null,false]"#);
        let loaded: RefusalViolation = serde_json::from_str(&wire).unwrap();
        assert!(loaded.types.is_none());

        // The legacy form is three elements and loads without a type too.
        let legacy: RefusalViolation =
            serde_json::from_str(r#"["wrong_type","/mode",null]"#).unwrap();
        assert!(legacy.types.is_none());
        assert!(legacy.path_truncated);

        // The in-memory violation keeps them, so the send-time rebuild can read them.
        assert_eq!(violation.types, types);
    }

    /// Issue #1234: the allowed variants live in memory only. The rendered refusal,
    /// the four-element wire and the legacy three-element wire carry none, and both
    /// wire forms load without them.
    #[test]
    fn a_union_violation_keeps_its_variants_in_memory_but_never_on_the_wire() {
        use crate::tools::profile_tools::schema::validate::{UnionBranch, UnionVariants};

        let union = Some(UnionVariants {
            branches: vec![UnionBranch::Discriminated {
                key: "kind".to_string(),
                value: "command".to_string(),
                required: vec!["run".to_string()],
            }],
        });
        let violation = RefusalViolation::with_union(
            "union_no_match",
            "/target".to_string(),
            None,
            false,
            union.clone(),
        );
        let diagnostic = RefusalDiagnostic::new("received_native", vec![violation.clone()]);
        assert_eq!(
            diagnostic.render(),
            r#"{"stage":"received_native","violations":[{"code":"union_no_match","path":"/target"}]}"#
        );

        let wire = serde_json::to_string(&violation).unwrap();
        assert_eq!(wire, r#"["union_no_match","/target",null,false]"#);
        assert!(
            serde_json::from_str::<RefusalViolation>(&wire)
                .unwrap()
                .union
                .is_none()
        );

        let legacy: RefusalViolation =
            serde_json::from_str(r#"["union_no_match","/target",null]"#).unwrap();
        assert!(legacy.union.is_none());

        assert_eq!(violation.union, union);
    }

    #[test]
    fn state_root_uses_commandagent_namespace_and_keeps_legacy_peer() {
        let root = crate::config::default_state_dir();
        assert!(root.ends_with("commandagent"));
        assert!(crate::runtime_paths::legacy_state_dir().ends_with("anvilminimal"));
    }

    #[test]
    fn session_save_writes_schema_version_and_loads_current() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());
        let mut session = SessionSnapshot::new();
        session.messages.push(ConversationMessage::user("hello"));

        let path = store.save(&session).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("\"schema_version\": 1"), "{text}");

        let loaded = store.load(&session.id).unwrap();
        assert_eq!(loaded.schema_version, SESSION_SCHEMA_VERSION);
        assert_eq!(loaded.messages, session.messages);
    }

    #[test]
    fn session_load_rejects_unknown_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());
        let session = SessionSnapshot::new();
        let session_dir = dir.path().join("sessions").join(&session.id);
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(
            session_dir.join("session.json"),
            format!(
                r#"{{"schema_version":999,"id":"{}","messages":[],"native_tools_disabled":false}}"#,
                session.id
            ),
        )
        .unwrap();

        let err = store.load(&session.id).unwrap_err().to_string();
        assert!(
            err.contains("unsupported session schema_version 999"),
            "{err}"
        );
    }

    #[test]
    fn default_store_reads_legacy_session_and_saves_to_canonical_root() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = dir.path().join("commandagent");
        let legacy = dir.path().join("anvilminimal");
        let session = SessionSnapshot::new();
        let legacy_dir = legacy.join("sessions").join(&session.id);
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(
            legacy_dir.join("session.json"),
            serde_json::to_string(&session).unwrap(),
        )
        .unwrap();
        let store = SessionStore {
            root: canonical.clone(),
            legacy_root: Some(legacy),
        };

        let loaded = store.load(&session.id).unwrap();
        assert_eq!(loaded.id, session.id);
        let saved = store.save(&loaded).unwrap();
        assert!(saved.starts_with(canonical));
    }

    /// Issue #1098 review fix 1 (blocker 2): an ordinary tool output that contains
    /// a refusal-shaped text and a size object is not a typed violation. The history
    /// scrubs it as before, so a registered value never returns to the stored history.
    #[test]
    fn an_ordinary_output_with_a_refusal_shape_does_not_restore_a_registered_value() {
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog
            .register_credential("DUMMY_API_KEY", "513 elements")
            .unwrap();
        crate::sensitive_data::install_scope(catalog, None, None);

        let refusal_shaped = format!(
            "profile_tool_refused: schema_violation: {}",
            serde_json::json!({
                "stage": "received_native",
                "violations": [{
                    "code": "too_many_elements",
                    "detail": "at least 513 elements, limit 512",
                    "path": "/",
                    "size": {"at_least": true, "limit": 512, "measured": 513, "unit": "elements"},
                }],
            })
        );
        let message = ConversationMessage::tool_result(
            "SubmitConfig",
            Some("call-issue-1098"),
            refusal_shaped,
        );
        crate::sensitive_data::set_current(None);
        assert!(
            !message.content.contains("513 elements"),
            "{}",
            message.content
        );
        assert!(
            message.content.contains("<redacted>"),
            "{}",
            message.content
        );
    }
}
