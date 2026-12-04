//! The one validator of the G2 protocol. Receipt and the check right before an
//! execution both call [`validate`]. It only answers: it never
//! changes, fills in, or removes a value.

use serde_json::Value;

use crate::state::{MeasuredSize, RefusalDiagnostic, RefusalViolation};

use super::MAX_DIAGNOSTICS;
use super::admission::{CompiledSchema, Node, ScalarKind};
use super::{SizeDetail, UNIT_BYTES, UNIT_ELEMENTS, UNIT_LEVELS};

const MAX_PATH_BYTES: usize = 128;

/// The marker the tool feedback writes before a schema refusal's data.
pub(crate) const REFUSAL_MARKER: &str = "profile_tool_refused: schema_violation: ";

/// A JSON type as a schema declares it or a value measures it (Issue #1222). The
/// vocabulary is closed, so a refusal can name only a type and never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JsonType {
    Object,
    Array,
    String,
    Integer,
    Number,
    Boolean,
    Null,
}

impl JsonType {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Array => "array",
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Null => "null",
        }
    }

    /// The type of a value as JSON measures it. `1.0` is a `number` and `1` is an
    /// `integer`, the same split the validator's scalar check makes.
    pub(crate) fn of(value: &Value) -> Self {
        match value {
            Value::Object(_) => Self::Object,
            Value::Array(_) => Self::Array,
            Value::String(_) => Self::String,
            Value::Bool(_) => Self::Boolean,
            Value::Null => Self::Null,
            Value::Number(number) if number.is_i64() || number.is_u64() => Self::Integer,
            Value::Number(_) => Self::Number,
        }
    }
}

/// The type a `wrong_type` refusal expected and the one it measured (Issue #1222).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TypeMismatch {
    pub(crate) expected: JsonType,
    pub(crate) got: JsonType,
}

/// The variants an `anyOf` allows, summarised from the compiled schema for a
/// `union_no_match` violation (Issue #1234). Every word it holds is schema
/// definition vocabulary — a declared key, a declared single-value `enum`, or a
/// closed JSON type name — never an argument value. It lives in memory only and
/// is never written to the refusal JSON, the wire, or the saved session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnionVariants {
    pub(crate) branches: Vec<UnionBranch>,
}

/// One allowed variant of an `anyOf`, as the schema declares it (Issue #1234).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UnionBranch {
    /// An `object` whose first ascending declared discriminator (a required key
    /// with a single-value `enum`) fixes one value. `required` holds the other
    /// required keys, in declaration order.
    Discriminated {
        key: String,
        value: String,
        required: Vec<String>,
    },
    /// An `object` with required keys and no fixed discriminator value.
    Required { keys: Vec<String> },
    /// An `object` with no required keys: its declared keys, or none.
    Keys { keys: Vec<String> },
    /// A `scalar` or `array`, named by a closed type (`string`, `array<object>`).
    Type(String),
    /// A nested `anyOf` deeper than the one expansion the summary makes.
    NestedUnion,
    /// A nested `anyOf` expanded one level (depth = 1).
    Union { branches: Vec<UnionBranch> },
}

/// The allowed variants of this `anyOf`. A branch that is itself an `anyOf` is
/// expanded one level; a deeper one becomes [`UnionBranch::NestedUnion`].
fn union_variants(branches: &[Node]) -> UnionVariants {
    UnionVariants {
        branches: branches
            .iter()
            .map(|branch| union_branch(branch, 0))
            .collect(),
    }
}

fn union_branch(node: &Node, depth: usize) -> UnionBranch {
    match node {
        Node::AnyOf(branches) if depth == 0 => UnionBranch::Union {
            branches: branches
                .iter()
                .map(|branch| union_branch(branch, 1))
                .collect(),
        },
        Node::AnyOf(_) => UnionBranch::NestedUnion,
        Node::Object {
            properties,
            required,
        } => {
            if let Some((key, value)) = discriminator(properties, required) {
                UnionBranch::Discriminated {
                    required: required
                        .iter()
                        .filter(|name| **name != key)
                        .cloned()
                        .collect(),
                    key,
                    value,
                }
            } else if !required.is_empty() {
                UnionBranch::Required {
                    keys: required.clone(),
                }
            } else {
                UnionBranch::Keys {
                    keys: properties.keys().cloned().collect(),
                }
            }
        }
        Node::Array { items, .. } => UnionBranch::Type(format!("array<{}>", type_name(items))),
        Node::Scalar { kind, .. } => UnionBranch::Type(scalar_type(*kind).label().to_string()),
    }
}

/// The first declared property, in ascending name order, that is required and
/// holds exactly one `enum` value. One value is how this subset fixes a
/// discriminator (there is no `const`).
fn discriminator(
    properties: &std::collections::BTreeMap<String, Node>,
    required: &[String],
) -> Option<(String, String)> {
    properties.iter().find_map(|(name, node)| {
        let Node::Scalar {
            enum_values: Some(values),
            ..
        } = node
        else {
            return None;
        };
        if !required.contains(name) {
            return None;
        }
        let [value] = values.as_slice() else {
            return None;
        };
        let value = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        Some((name.clone(), value))
    })
}

/// The closed type name of a node, for an `array<...>` summary.
fn type_name(node: &Node) -> &'static str {
    match node {
        Node::Object { .. } => "object",
        Node::Array { .. } => "array",
        Node::AnyOf(_) => "union",
        Node::Scalar { kind, .. } => scalar_type(*kind).label(),
    }
}

/// One reason an argument was refused. A path can hold a key the model sent, so
/// it is bounded data and is never read as an instruction. A size refusal also
/// carries the limit and the measured value (Issue #1087). A `wrong_type`
/// refusal also carries the two type names (Issue #1222).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Violation {
    pub(crate) path: String,
    pub(crate) code: &'static str,
    pub(crate) detail: Option<SizeDetail>,
    /// The expected and measured types, for a `wrong_type` violation only.
    pub(crate) types: Option<TypeMismatch>,
    /// The allowed variants, for a `union_no_match` violation only (Issue #1234).
    /// Memory only: never the refusal JSON, the wire, or the saved session.
    pub(crate) union: Option<UnionVariants>,
    /// The path was longer than the bound, so only its prefix is kept and the
    /// rest is no longer known (Issue #1129 review).
    pub(crate) path_truncated: bool,
}

impl Violation {
    pub(crate) const fn new(path: String, code: &'static str) -> Self {
        Self {
            path,
            code,
            detail: None,
            types: None,
            union: None,
            path_truncated: false,
        }
    }

    pub(crate) const fn sized(path: String, code: &'static str, detail: SizeDetail) -> Self {
        Self {
            path,
            code,
            detail: Some(detail),
            types: None,
            union: None,
            path_truncated: false,
        }
    }
}

/// At most [`MAX_DIAGNOSTICS`] violations, in the order the walk met them.
pub(crate) fn validate(schema: &CompiledSchema, value: &Value) -> Result<(), Vec<Violation>> {
    let mut violations = Vec::new();
    if let Some((code, detail)) = over_limit(schema, value) {
        violations.push(Violation::sized("/".to_string(), code, detail));
        return Err(violations);
    }
    walk(schema.root(), value, "", &mut violations);
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// The limits apply to a value that came without raw text as well, such as an
/// argument given directly to the public registry.
fn over_limit(schema: &CompiledSchema, value: &Value) -> Option<(&'static str, SizeDetail)> {
    let limits = schema.limits();
    let (depth, elements) = measure(value);
    if depth > limits.depth {
        return Some((
            "arguments_too_deep",
            SizeDetail::exact(depth, limits.depth, UNIT_LEVELS),
        ));
    }
    if elements > limits.elements {
        return Some((
            "too_many_elements",
            SizeDetail::exact(elements, limits.elements, UNIT_ELEMENTS),
        ));
    }
    let bytes = serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len());
    (bytes > limits.argument_bytes).then(|| {
        (
            "arguments_too_large",
            SizeDetail::exact(bytes, limits.argument_bytes, UNIT_BYTES),
        )
    })
}

fn measure(value: &Value) -> (usize, usize) {
    match value {
        Value::Object(members) => measure_children(members.values()),
        Value::Array(items) => measure_children(items.iter()),
        _ => (0, 1),
    }
}

fn measure_children<'a>(children: impl Iterator<Item = &'a Value>) -> (usize, usize) {
    let (mut depth, mut elements) = (0, 1);
    for child in children {
        let (child_depth, child_elements) = measure(child);
        depth = depth.max(child_depth);
        elements += child_elements;
    }
    (depth + 1, elements)
}

fn walk(node: &Node, value: &Value, path: &str, out: &mut Vec<Violation>) {
    match node {
        Node::Object {
            properties,
            required,
        } => {
            let Some(members) = value.as_object() else {
                return push_wrong_type(out, path, JsonType::Object, JsonType::of(value));
            };
            for name in required {
                if !members.contains_key(name) {
                    push(out, &child(path, name), "missing_required");
                }
            }
            for (name, member) in members {
                match properties.get(name) {
                    Some(property) => walk(property, member, &child(path, name), out),
                    None => push(out, &child(path, name), "unknown_key"),
                }
            }
        }
        Node::Array {
            items,
            min_items,
            max_items,
        } => {
            let Some(values) = value.as_array() else {
                return push_wrong_type(out, path, JsonType::Array, JsonType::of(value));
            };
            if min_items.is_some_and(|min| values.len() < min) {
                push(out, path, "too_few_items");
            }
            if max_items.is_some_and(|max| values.len() > max) {
                push(out, path, "too_many_items");
            }
            for (index, item) in values.iter().enumerate() {
                walk(items, item, &child(path, &index.to_string()), out);
            }
        }
        Node::AnyOf(branches) => {
            let matched = branches.iter().any(|branch| {
                let mut trial = Vec::new();
                walk(branch, value, path, &mut trial);
                trial.is_empty()
            });
            if !matched {
                push_union(out, path, union_variants(branches));
            }
        }
        Node::Scalar {
            kind,
            enum_values,
            min_length,
            max_length,
            pattern,
        } => {
            let Some(code) = scalar_violation(
                *kind,
                enum_values.as_deref(),
                (*min_length, *max_length),
                pattern.as_ref(),
                value,
            ) else {
                return;
            };
            let types = (code == "wrong_type").then(|| TypeMismatch {
                expected: scalar_type(*kind),
                got: JsonType::of(value),
            });
            push_with(out, path, code, types);
        }
    }
}

fn scalar_type(kind: ScalarKind) -> JsonType {
    match kind {
        ScalarKind::String => JsonType::String,
        ScalarKind::Integer { .. } => JsonType::Integer,
        ScalarKind::Number { .. } => JsonType::Number,
        ScalarKind::Boolean => JsonType::Boolean,
        ScalarKind::Null => JsonType::Null,
    }
}

fn scalar_violation(
    kind: ScalarKind,
    enum_values: Option<&[Value]>,
    lengths: (Option<usize>, Option<usize>),
    pattern: Option<&regex::Regex>,
    value: &Value,
) -> Option<&'static str> {
    if !kind.accepts(value) {
        return Some("wrong_type");
    }
    if enum_values.is_some_and(|values| !values.contains(value)) {
        return Some("enum_mismatch");
    }
    if let Some(text) = value.as_str() {
        let length = text.chars().count();
        if lengths.0.is_some_and(|min| length < min) {
            return Some("string_too_short");
        }
        if lengths.1.is_some_and(|max| length > max) {
            return Some("string_too_long");
        }
        if pattern.is_some_and(|pattern| !pattern.is_match(text)) {
            return Some("pattern_mismatch");
        }
    }
    kind.bound_violation(value)
}

fn child(path: &str, name: &str) -> String {
    let mut joined = String::with_capacity(path.len() + name.len() + 1);
    joined.push_str(path);
    joined.push('/');
    joined.push_str(name);
    joined
}

fn push(out: &mut Vec<Violation>, path: &str, code: &'static str) {
    push_with(out, path, code, None);
}

/// A `wrong_type` violation carries only the two type names, never the value that
/// was measured (Issue #1222).
fn push_wrong_type(out: &mut Vec<Violation>, path: &str, expected: JsonType, got: JsonType) {
    push_with(
        out,
        path,
        "wrong_type",
        Some(TypeMismatch { expected, got }),
    );
}

/// A `union_no_match` violation also carries the allowed variants, from the
/// compiled schema alone, so the feedback can name them (Issue #1234).
fn push_union(out: &mut Vec<Violation>, path: &str, union: UnionVariants) {
    if let Some(violation) = push_with(out, path, "union_no_match", None) {
        violation.union = Some(union);
    }
}

fn push_with<'a>(
    out: &'a mut Vec<Violation>,
    path: &str,
    code: &'static str,
    types: Option<TypeMismatch>,
) -> Option<&'a mut Violation> {
    if out.len() >= MAX_DIAGNOSTICS {
        return None;
    }
    let path = if path.is_empty() { "/" } else { path };
    // The path holds keys the model sent. Scrub the whole value before the bound,
    // so a registered value that straddles the cut is never left as a fragment
    // (Issue #1129 review B1). The bound and the JSON encoding come after.
    let scrubbed = crate::sensitive_data::scrub_active(path);
    let mut violation = Violation::new(truncate(&scrubbed).to_string(), code);
    violation.types = types;
    // Say that the rest of the path is unknown: a later scope may register a value
    // that this cut left as a fragment, so the send-time assembly must not trust
    // the prefix (Issue #1129 review).
    violation.path_truncated = scrubbed.len() > MAX_PATH_BYTES;
    out.push(violation);
    out.last_mut()
}

fn truncate(path: &str) -> &str {
    let mut end = path.len().min(MAX_PATH_BYTES);
    while !path.is_char_boundary(end) {
        end -= 1;
    }
    &path[..end]
}

/// The typed refusal a set of violations makes, with the stage it was found at
/// (Issue #1129). This is what the tool message carries and the send-time
/// assembly reads, so the model-facing refusal no longer depends on the masked
/// body.
pub(crate) fn diagnostic(stage: &str, violations: &[Violation]) -> RefusalDiagnostic {
    RefusalDiagnostic::new(
        stage,
        violations
            .iter()
            .map(|violation| {
                if violation.union.is_some() {
                    return RefusalViolation::with_union(
                        violation.code,
                        violation.path.clone(),
                        violation.detail.map(MeasuredSize::from_detail),
                        violation.path_truncated,
                        violation.union.clone(),
                    );
                }
                RefusalViolation::with_types(
                    violation.code,
                    violation.path.clone(),
                    violation.detail.map(MeasuredSize::from_detail),
                    violation.path_truncated,
                    violation.types,
                )
            })
            .collect(),
    )
}

/// Removes the phrase and the size data from a typed refusal, leaving the
/// scrubbable path and code. The pre-send scrub then sees no numbers.
pub(crate) fn strip_sizes(content: &str, sizes: &[Option<SizeDetail>]) -> String {
    rewrite_refusal(content, |value| {
        let Some(violations) = value.get_mut("violations").and_then(Value::as_array_mut) else {
            return;
        };
        for (index, violation) in violations.iter_mut().enumerate() {
            if sizes.get(index).copied().flatten().is_none() {
                continue;
            }
            if let Some(violation) = violation.as_object_mut() {
                violation.remove("detail");
                violation.remove("size");
            }
        }
    })
}

/// Puts the phrase and the size data back from the typed refusal, when the
/// scrubbed body still holds the same stage, codes, paths and order. `None` when a
/// registered value changed the marker or the structure, so the caller can build
/// the refusal from the typed data alone instead (Issue #1129).
pub(crate) fn restore_typed(
    content: &str,
    diagnostic: &RefusalDiagnostic,
    scrub_path: &dyn Fn(&str) -> String,
) -> Option<String> {
    let marker = content.find(REFUSAL_MARKER)?;
    let after_marker = marker + REFUSAL_MARKER.len();
    let relative = content[after_marker..].find('{')?;
    let start = after_marker + relative;
    let (mut value, end) = first_json_value(&content[start..])?;
    if value.get("stage").and_then(Value::as_str) != Some(diagnostic.stage.as_str()) {
        return None;
    }
    let current = value.get("violations")?.as_array()?;
    if current.len() != diagnostic.violations.len() {
        return None;
    }
    for (index, expected) in diagnostic.violations.iter().enumerate() {
        let violation = current.get(index)?;
        if violation.get("code").and_then(Value::as_str) != Some(expected.code.as_str()) {
            return None;
        }
        let path = safe_path(expected, scrub_path);
        if violation.get("path").and_then(Value::as_str) != Some(path.as_str()) {
            return None;
        }
    }
    let violations = value.get_mut("violations")?.as_array_mut()?;
    for (index, expected) in diagnostic.violations.iter().enumerate() {
        let violation = violations.get_mut(index).and_then(Value::as_object_mut)?;
        match expected.detail() {
            Some(detail) => {
                violation.insert("detail".to_string(), Value::String(detail.phrase()));
                violation.insert("size".to_string(), detail.data());
            }
            None => {
                violation.remove("detail");
                violation.remove("size");
            }
        }
    }
    let mut out = String::with_capacity(content.len());
    out.push_str(&content[..start]);
    out.push_str(&value.to_string());
    out.push_str(&content[start + end..]);
    Some(out)
}

/// The refusal JSON built only from the typed refusal, for a body whose marker or
/// structure a registered value changed (Issue #1129). A path is the model's own
/// text: the whole value is scrubbed first, then bounded, then encoded.
pub(crate) fn render_scrubbed(
    diagnostic: &RefusalDiagnostic,
    scrub_path: &dyn Fn(&str) -> String,
) -> String {
    let violations = diagnostic
        .violations
        .iter()
        .map(|violation| {
            let path = safe_path(violation, scrub_path);
            match violation.detail() {
                Some(detail) => serde_json::json!({
                    "path": path,
                    "code": violation.code,
                    "detail": detail.phrase(),
                    "size": detail.data(),
                }),
                None => serde_json::json!({"path": path, "code": violation.code}),
            }
        })
        .collect::<Vec<_>>();
    serde_json::json!({"stage": diagnostic.stage, "violations": violations}).to_string()
}

/// The path to write at send time. A path cut at the bound is unverifiable, so it
/// becomes a fixed marker; an intact path is scrubbed whole, and a scrub result
/// that would still exceed the bound becomes the marker too (Issue #1129 review).
pub(crate) fn safe_path(
    violation: &RefusalViolation,
    scrub_path: &dyn Fn(&str) -> String,
) -> String {
    if violation.path_truncated {
        return REDACTED_PATH.to_string();
    }
    let scrubbed = scrub_path(&violation.path);
    if scrubbed.len() > MAX_PATH_BYTES {
        REDACTED_PATH.to_string()
    } else {
        scrubbed
    }
}

/// A copy of the typed refusal whose paths are safe to write at send time. It is
/// used to rebuild a size-less refusal with today's scrub, in today's short or
/// summary shape and under today's bound (Issue #1129 review).
pub(crate) fn sanitized(
    diagnostic: &RefusalDiagnostic,
    scrub_path: &dyn Fn(&str) -> String,
) -> RefusalDiagnostic {
    RefusalDiagnostic::new(
        &diagnostic.stage,
        diagnostic
            .violations
            .iter()
            .map(|violation| {
                let mut copy = RefusalViolation::with_types(
                    &violation.code,
                    safe_path(violation, scrub_path),
                    violation.size,
                    false,
                    violation.types,
                );
                copy.union = violation.union.clone();
                copy
            })
            .collect(),
    )
}

pub(crate) const REDACTED_PATH: &str = "<redacted>";

/// The refusal JSON that follows the first marker, with the text around it kept
/// as it is. `content` is left unchanged when there is no marker or JSON.
fn rewrite_refusal(content: &str, change: impl FnOnce(&mut Value)) -> String {
    let Some(marker) = content.find(REFUSAL_MARKER) else {
        return content.to_string();
    };
    let after_marker = marker + REFUSAL_MARKER.len();
    let Some(relative) = content[after_marker..].find('{') else {
        return content.to_string();
    };
    let start = after_marker + relative;
    let Some((mut value, end)) = first_json_value(&content[start..]) else {
        return content.to_string();
    };
    change(&mut value);
    let mut out = String::with_capacity(content.len());
    out.push_str(&content[..start]);
    out.push_str(&value.to_string());
    out.push_str(&content[start + end..]);
    out
}

fn first_json_value(text: &str) -> Option<(Value, usize)> {
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<Value>();
    let value = stream.next()?.ok()?;
    Some((value, stream.byte_offset()))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::admission::{CompiledSchema, compile};
    use super::super::{Limits, MAX_DIAGNOSTICS};
    use super::{JsonType, TypeMismatch, diagnostic, validate};

    fn schema(root: Value) -> CompiledSchema {
        compile(&root, Limits::OPENING).unwrap()
    }

    fn codes(schema: &CompiledSchema, value: Value) -> Vec<&'static str> {
        validate(schema, &value)
            .err()
            .unwrap_or_default()
            .iter()
            .map(|violation| violation.code)
            .collect()
    }

    fn settings() -> CompiledSchema {
        schema(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["mode", "retries", "tags", "target"],
            "properties": {
                "mode": {"type": "string", "enum": ["fast", "safe"]},
                "retries": {"type": "integer", "minimum": 1, "maximum": 3},
                "ratio": {"type": "number", "minimum": 0.5, "maximum": 1.5},
                "name": {"type": "string", "minLength": 2, "maxLength": 3, "pattern": "^[a-z]+$"},
                "enabled": {"type": "boolean"},
                "note": {"type": "null"},
                "tags": {"type": "array", "minItems": 1, "maxItems": 2, "items": {"type": "string"}},
                "target": {"anyOf": [
                    {"type": "object", "additionalProperties": false, "required": ["host"],
                     "properties": {"host": {"type": "string"}}},
                    {"type": "integer"},
                ]},
            },
        }))
    }

    fn valid() -> Value {
        json!({"mode": "fast", "retries": 1, "tags": ["a"], "target": {"host": "h"}})
    }

    fn with(key: &str, value: Value) -> Value {
        let mut base = valid();
        base[key] = value;
        base
    }

    #[test]
    fn a_nested_object_array_and_union_pass() {
        let schema = settings();
        assert_eq!(codes(&schema, valid()), Vec::<&str>::new());
        assert_eq!(codes(&schema, with("target", json!(7))), Vec::<&str>::new());
    }

    #[test]
    fn each_constraint_refuses_on_its_own() {
        let schema = settings();
        let cases = [
            (with("mode", json!("slow")), "enum_mismatch"),
            (with("mode", json!(1)), "wrong_type"),
            (with("mode", Value::Null), "wrong_type"),
            (with("retries", json!(0)), "below_minimum"),
            (with("retries", json!(4)), "above_maximum"),
            (with("retries", json!(1.0)), "wrong_type"),
            (with("retries", json!("1")), "wrong_type"),
            (with("ratio", json!(0.49)), "below_minimum"),
            (with("ratio", json!(1.51)), "above_maximum"),
            (with("name", json!("a")), "string_too_short"),
            (with("name", json!("abcd")), "string_too_long"),
            (with("name", json!("A1")), "pattern_mismatch"),
            (with("enabled", json!("true")), "wrong_type"),
            (with("note", json!(0)), "wrong_type"),
            (with("tags", json!([])), "too_few_items"),
            (with("tags", json!(["a", "b", "c"])), "too_many_items"),
            (with("tags", json!([1])), "wrong_type"),
            (with("target", json!("h")), "union_no_match"),
            (with("target", json!({"host": 1})), "union_no_match"),
            (
                with("target", json!({"host": "h", "x": 1})),
                "union_no_match",
            ),
            (with("extra", json!(1)), "unknown_key"),
        ];
        for (value, code) in cases {
            assert_eq!(codes(&schema, value.clone()), vec![code], "{value}");
        }
        for key in ["mode", "retries", "tags", "target"] {
            let mut value = valid();
            value.as_object_mut().unwrap().remove(key);
            assert_eq!(codes(&schema, value), vec!["missing_required"], "{key}");
        }
    }

    /// Issue #1222: only a `wrong_type` violation carries the two type names, and
    /// only the closed vocabulary. The rendered refusal and its event keep today's
    /// bytes, so the types stay outside the JSON.
    #[test]
    fn a_wrong_type_names_the_expected_and_measured_types_only() {
        let schema = settings();
        let typed = |value: Value| {
            let refused = validate(&schema, &value).unwrap_err();
            assert_eq!(refused.len(), 1, "{value}");
            assert_eq!(refused[0].code, "wrong_type", "{value}");
            refused[0].types
        };
        for (value, expected, got) in [
            (with("mode", json!(1)), JsonType::String, JsonType::Integer),
            (with("mode", Value::Null), JsonType::String, JsonType::Null),
            (
                with("retries", json!(1.0)),
                JsonType::Integer,
                JsonType::Number,
            ),
            (
                with("retries", json!(1.5)),
                JsonType::Integer,
                JsonType::Number,
            ),
            (
                with("enabled", json!("true")),
                JsonType::Boolean,
                JsonType::String,
            ),
            (with("note", json!(0)), JsonType::Null, JsonType::Integer),
            (with("tags", json!({})), JsonType::Array, JsonType::Object),
        ] {
            assert_eq!(
                typed(value.clone()),
                Some(TypeMismatch { expected, got }),
                "{value}"
            );
        }
        // The root object's own mismatch is typed too.
        assert_eq!(
            validate(&schema, &json!("mode")).unwrap_err()[0].types,
            Some(TypeMismatch {
                expected: JsonType::Object,
                got: JsonType::String,
            })
        );
        // Every other code carries none.
        for (value, code) in [
            (with("mode", json!("slow")), "enum_mismatch"),
            (with("retries", json!(0)), "below_minimum"),
            (with("name", json!("a")), "string_too_short"),
            (with("tags", json!([])), "too_few_items"),
            (with("target", json!("h")), "union_no_match"),
            (with("extra", json!(1)), "unknown_key"),
        ] {
            let refused = validate(&schema, &value).unwrap_err();
            assert_eq!(refused[0].code, code, "{value}");
            assert!(refused[0].types.is_none(), "{value}");
        }
        // The refusal JSON is today's: the types are not in it.
        let rendered = diagnostic(
            "received_native",
            &validate(&schema, &with("mode", json!(1))).unwrap_err(),
        )
        .render();
        assert_eq!(
            rendered,
            r#"{"stage":"received_native","violations":[{"code":"wrong_type","path":"/mode"}]}"#
        );
        assert!(!rendered.contains("expected") && !rendered.contains("got"));
    }

    #[test]
    fn each_bound_admits_its_edge() {
        let schema = settings();
        for value in [
            with("retries", json!(3)),
            with("ratio", json!(0.5)),
            with("ratio", json!(1.5)),
            with("name", json!("ab")),
            with("name", json!("abc")),
            with("tags", json!(["a", "b"])),
        ] {
            assert_eq!(codes(&schema, value.clone()), Vec::<&str>::new(), "{value}");
        }
    }

    #[test]
    fn a_nested_unknown_or_missing_key_is_named_by_its_path() {
        let schema = schema(json!({
            "type": "object", "additionalProperties": false, "required": ["a"],
            "properties": {"a": {
                "type": "object", "additionalProperties": false, "required": ["b"],
                "properties": {"b": {"type": "string"}},
            }},
        }));
        let refused = validate(&schema, &json!({"a": {"c": 1}})).unwrap_err();
        let paths = refused
            .iter()
            .map(|violation| (violation.path.as_str(), violation.code))
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            vec![("/a/b", "missing_required"), ("/a/c", "unknown_key")]
        );
    }

    #[test]
    fn the_diagnostics_are_bounded_in_count_and_length() {
        let schema = schema(json!({
            "type": "object", "additionalProperties": false, "properties": {},
        }));
        let mut members = serde_json::Map::new();
        for index in 0..32 {
            members.insert(format!("{index}-{}", "é".repeat(200)), json!(1));
        }
        let refused = validate(&schema, &Value::Object(members)).unwrap_err();
        assert_eq!(refused.len(), MAX_DIAGNOSTICS);
        assert!(refused.iter().all(|violation| violation.path.len() <= 128));
        assert!(diagnostic("received", &refused).render().len() <= 2048);
    }

    #[test]
    fn the_value_limits_hold_without_raw_text() {
        let limits = Limits {
            argument_bytes: 16,
            depth: 2,
            elements: 3,
            schema_bytes: Limits::OPENING.schema_bytes,
        };
        let schema = compile(
            &json!({
                "type": "object", "additionalProperties": false,
                "properties": {"s": {"type": "string"}},
            }),
            limits,
        )
        .unwrap();
        assert_eq!(codes(&schema, json!({"s": "a"})), Vec::<&str>::new());
        assert_eq!(
            codes(&schema, json!({"a": [[]]})),
            vec!["arguments_too_deep"]
        );
        assert_eq!(
            codes(&schema, json!({"a": 1, "b": 2, "c": 3})),
            vec!["too_many_elements"]
        );
        assert_eq!(
            codes(&schema, json!({"s": "0123456789"})),
            vec!["arguments_too_large"]
        );
    }

    /// Issue #1087, Issue #1098: a size refusal carries the limit and the measured
    /// value both as the phrase and as data, so the history can rebuild the phrase
    /// after its scrub. Every other code's JSON stays exactly as it was.
    #[test]
    fn a_size_refusal_reports_the_limit_and_the_measured_value() {
        let limits = Limits {
            argument_bytes: 16,
            depth: 2,
            elements: 3,
            schema_bytes: Limits::OPENING.schema_bytes,
        };
        let schema = compile(
            &json!({
                "type": "object", "additionalProperties": false,
                "properties": {"s": {"type": "string"}},
            }),
            limits,
        )
        .unwrap();
        for (value, code, detail, size) in [
            (
                json!({"a": [[]]}),
                "arguments_too_deep",
                "3 levels, limit 2",
                json!({"measured": 3, "limit": 2, "unit": "levels", "at_least": false}),
            ),
            (
                json!({"a": 1, "b": 2, "c": 3}),
                "too_many_elements",
                "4 elements, limit 3",
                json!({"measured": 4, "limit": 3, "unit": "elements", "at_least": false}),
            ),
            (
                json!({"s": "0123456789"}),
                "arguments_too_large",
                "18 bytes, limit 16",
                json!({"measured": 18, "limit": 16, "unit": "bytes", "at_least": false}),
            ),
        ] {
            let rendered: Value = serde_json::from_str(
                &diagnostic("before_execution", &validate(&schema, &value).unwrap_err()).render(),
            )
            .unwrap();
            assert_eq!(
                rendered["violations"][0],
                json!({"path": "/", "code": code, "detail": detail, "size": size}),
                "{value}"
            );
        }

        // An ordinary refusal keeps its two fields, with no `detail`.
        let settings = settings();
        let rendered: Value = serde_json::from_str(
            &diagnostic(
                "before_execution",
                &validate(&settings, &with("mode", json!("slow"))).unwrap_err(),
            )
            .render(),
        )
        .unwrap();
        assert_eq!(
            rendered["violations"][0],
            json!({"path": "/mode", "code": "enum_mismatch"})
        );
        assert!(rendered["violations"][0].get("detail").is_none());
    }

    /// Issue #1234: a `union_no_match` names each path's allowed variants from the
    /// schema alone. A discriminated object, a plain required object, a typeless
    /// `anyOf` and a nested `anyOf` are all summarised, and every refusal JSON and
    /// wire keeps today's bytes.
    #[test]
    fn a_union_no_match_carries_the_allowed_variants_in_memory_only() {
        use super::UnionBranch;

        let schema = schema(json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "target": {"anyOf": [
                    {"type": "object", "additionalProperties": false,
                     "required": ["kind", "host"],
                     "properties": {
                         "kind": {"type": "string", "enum": ["ssh"]},
                         "host": {"type": "string"},
                     }},
                    {"type": "string"},
                    {"type": "array", "items": {"type": "object", "additionalProperties": false,
                     "properties": {}}},
                ]},
                "plain": {"anyOf": [
                    {"type": "object", "additionalProperties": false,
                     "required": ["a", "c"], "properties": {"a": {"type": "string"}, "c": {"type": "string"}}},
                    {"type": "object", "additionalProperties": false,
                     "properties": {"b": {"type": "string"}}},
                ]},
                "nested": {"anyOf": [
                    {"anyOf": [{"type": "integer"}, {"type": "object", "additionalProperties": false, "properties": {}}]},
                ]},
            },
        }));
        let refused = |value: Value, path: &str| {
            validate(&schema, &value)
                .unwrap_err()
                .into_iter()
                .find(|violation| violation.code == "union_no_match" && violation.path == path)
                .unwrap_or_else(|| panic!("a union_no_match at {path}"))
        };

        let discriminated = refused(json!({"target": 1, "plain": 1, "nested": 1}), "/target");
        assert_eq!(discriminated.path, "/target");
        let union = discriminated.union.clone().expect("variants");
        assert_eq!(
            union.branches,
            vec![
                UnionBranch::Discriminated {
                    key: "kind".to_string(),
                    value: "ssh".to_string(),
                    required: vec!["host".to_string()],
                },
                UnionBranch::Type("string".to_string()),
                UnionBranch::Type("array<object>".to_string()),
            ]
        );

        let plain = refused(json!({"target": "h", "plain": 1, "nested": 1}), "/plain");
        assert_eq!(
            plain.union.unwrap().branches,
            vec![
                UnionBranch::Required {
                    keys: vec!["a".to_string(), "c".to_string()],
                },
                UnionBranch::Keys {
                    keys: vec!["b".to_string()],
                },
            ]
        );

        let nested = refused(
            json!({"target": "h", "plain": {"a": "x", "c": "y"}, "nested": true}),
            "/nested",
        );
        assert_eq!(
            nested.union.unwrap().branches,
            vec![UnionBranch::Union {
                branches: vec![
                    UnionBranch::Type("integer".to_string()),
                    UnionBranch::Keys { keys: Vec::new() },
                ],
            }]
        );

        // The refusal JSON and the wire keep today's bytes: the variants are memory only.
        let rendered = diagnostic("received_native", std::slice::from_ref(&discriminated)).render();
        assert_eq!(
            rendered,
            r#"{"stage":"received_native","violations":[{"code":"union_no_match","path":"/target"}]}"#
        );
        assert!(!rendered.contains("ssh") && !rendered.contains("kind"));
        let diagnostic = diagnostic("received_native", &[discriminated]);
        let wire = serde_json::to_string(&diagnostic.violations[0]).unwrap();
        assert_eq!(wire, r#"["union_no_match","/target",null,false]"#);
        assert!(diagnostic.violations[0].union.is_some());
    }

    /// Issue #1234: a nested `anyOf` deeper than one expansion becomes
    /// `nested_union`, so the summary stops rather than recursing without a bound.
    #[test]
    fn a_deeply_nested_any_of_stops_at_one_expansion() {
        use super::{UnionBranch, union_branch};

        let schema = schema(json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "deep": {"anyOf": [
                    {"anyOf": [
                        {"anyOf": [{"type": "string"}]},
                    ]},
                ]},
            },
        }));
        let root = schema.root();
        let super::super::admission::Node::Object { properties, .. } = root else {
            panic!("the root is an object");
        };
        let Some(super::super::admission::Node::AnyOf(branches)) = properties.get("deep") else {
            panic!("deep is an anyOf");
        };
        assert_eq!(
            union_branch(&branches[0], 0),
            UnionBranch::Union {
                branches: vec![UnionBranch::NestedUnion],
            }
        );
    }
}
