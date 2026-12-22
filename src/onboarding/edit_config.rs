//! Byte-preserving edits of one key inside an existing `[preset.<name>]` table
//! (Issue #1366). The rest of the file is never rebuilt: only the value's raw
//! slice is replaced, or one line is inserted after the table's last key-value
//! line.

use std::path::Path;

use anyhow::bail;

use crate::sensitive_data::MAX_DOTENV_BYTES;

use super::detect;
use super::write_config::PresetProvider;

const PRESET_KEY_MODEL: &str = "model";
const PRESET_KEY_PROVIDER: &str = "provider";

fn allowed_provider_values() -> [&'static str; PresetProvider::ALL.len()] {
    PresetProvider::ALL.map(PresetProvider::as_str)
}

fn provider_choices() -> String {
    let values = allowed_provider_values();
    let (last, rest) = values
        .split_last()
        .expect("PresetProvider::ALL is not empty");
    format!("{}, or {last}", rest.join(", "))
}

fn validate_setting(path: &Path, key: &str, value: &str) -> anyhow::Result<()> {
    match key {
        PRESET_KEY_MODEL => {
            if !detect::model_id_writable(value) {
                bail!(
                    "{}: `model` must be a model ID of letters, digits, and . _ : / @ + -",
                    path.display()
                );
            }
        }
        PRESET_KEY_PROVIDER => {
            if !allowed_provider_values().contains(&value) {
                bail!(
                    "{}: `provider` must be one of {}",
                    path.display(),
                    provider_choices()
                );
            }
        }
        _ => bail!(
            "{}: preset key `{key}` is not editable here",
            path.display()
        ),
    }
    Ok(())
}

fn header_matches(line: &str, preset: &str) -> bool {
    let line = crate::config::strip_toml_comment(line).trim();
    let Some(inner) = line
        .strip_prefix('[')
        .and_then(|line| line.strip_suffix(']'))
    else {
        return false;
    };
    let Some(name) = inner.trim().strip_prefix("preset.") else {
        return false;
    };
    name.trim() == preset
}

fn line_bounds(text: &str, offset: usize) -> Option<(usize, usize)> {
    let offset = offset.min(text.len());
    let line_start = text[..offset]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let line_end = text[offset..]
        .find('\n')
        .map(|index| offset + index)
        .unwrap_or(text.len());
    Some((line_start, line_end))
}

fn newline_style(bytes: &[u8]) -> &'static str {
    match bytes.iter().position(|byte| *byte == b'\n') {
        Some(index) if index > 0 && bytes[index - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

fn encoded_value(path: &Path, value: &str) -> anyhow::Result<String> {
    let rendered = toml_edit::Value::from(value.to_string()).to_string();
    if !(rendered.starts_with('"') && rendered.ends_with('"') && rendered.len() >= 2) {
        bail!("{}: could not encode the new value", path.display());
    }
    Ok(rendered)
}

fn expected_table(
    path: &Path,
    original: &toml::Table,
    preset: &str,
    key: &str,
    value: &str,
) -> anyhow::Result<toml::Table> {
    let mut expected = original.clone();
    let Some(table) = expected
        .get_mut("preset")
        .and_then(toml::Value::as_table_mut)
        .and_then(|presets| presets.get_mut(preset))
        .and_then(toml::Value::as_table_mut)
    else {
        bail!("{}: [preset.{preset}] is not a table", path.display());
    };
    table.insert(key.to_string(), toml::Value::String(value.to_string()));
    Ok(expected)
}

fn verify_result(
    path: &Path,
    original: &toml::Table,
    bytes: &[u8],
    preset: &str,
    key: &str,
    value: &str,
) -> anyhow::Result<()> {
    if bytes.len() > MAX_DOTENV_BYTES {
        bail!("{}: the updated file would exceed 1 MiB", path.display());
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("{}: the updated file is not valid UTF-8", path.display()))?;
    if text.contains("${") {
        bail!(
            "{}: the updated file would contain an environment reference",
            path.display()
        );
    }
    let updated: toml::Table = text.parse().map_err(|_| {
        anyhow::anyhow!(
            "{}: the updated file is not valid TOML syntax",
            path.display()
        )
    })?;
    let expected = expected_table(path, original, preset, key, value)?;
    if updated != expected {
        bail!(
            "{}: the edit would change more than preset.{preset}.{key}",
            path.display()
        );
    }
    Ok(())
}

/// Replace `preset.<preset>.<key>` with `value`, or insert one line for it.
///
/// Only a basic single-line string value or an absent key is accepted, and the
/// table must be an explicit `[preset.<preset>]` header. The bytes before and
/// after the edited span are verified to be unchanged.
pub(crate) fn edit_preset_setting(
    path: &Path,
    original: &[u8],
    preset: &str,
    key: &str,
    value: &str,
) -> anyhow::Result<Vec<u8>> {
    if original.len() > MAX_DOTENV_BYTES {
        bail!("{}: the file exceeds the 1 MiB size limit", path.display());
    }
    if original.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bail!(
            "{}: the file starts with a byte order mark; refusing to rewrite it",
            path.display()
        );
    }
    let text = std::str::from_utf8(original)
        .map_err(|_| anyhow::anyhow!("{}: the file is not valid UTF-8", path.display()))?;
    if text.contains("${") {
        bail!(
            "{}: the file contains an environment reference (`${{...}}`); refusing to rewrite it automatically",
            path.display()
        );
    }
    validate_setting(path, key, value)?;
    let original_table: toml::Table = text
        .parse()
        .map_err(|_| anyhow::anyhow!("{}: the file is not valid TOML syntax", path.display()))?;
    let document = toml_edit::ImDocument::parse(text)
        .map_err(|_| anyhow::anyhow!("{}: the file is not valid TOML syntax", path.display()))?;
    let root = document.as_table();
    let Some(preset_group) = root
        .get("preset")
        .and_then(toml_edit::Item::as_table)
        .filter(|table| !table.is_dotted())
    else {
        bail!(
            "{}: preset definitions are not an explicit [preset.<name>] table",
            path.display()
        );
    };
    let Some(preset_item) = preset_group.get(preset) else {
        bail!("{}: [preset.{preset}] is not defined", path.display());
    };
    if preset_item.is_inline_table() || preset_item.is_array_of_tables() {
        bail!(
            "{}: [preset.{preset}] must be an explicit table, not an inline table or array of tables",
            path.display()
        );
    }
    let Some(table) = preset_item.as_table().filter(|table| !table.is_dotted()) else {
        bail!(
            "{}: [preset.{preset}] must be an explicit table definition",
            path.display()
        );
    };
    if table.is_implicit() {
        bail!(
            "{}: [preset.{preset}] has no explicit header",
            path.display()
        );
    }
    let Some(span) = table.span() else {
        bail!(
            "{}: [preset.{preset}] has no source location",
            path.display()
        );
    };
    let Some((header_line_start, header_line_end)) = line_bounds(text, span.start) else {
        bail!(
            "{}: [preset.{preset}] has no source location",
            path.display()
        );
    };
    if !header_matches(&text[header_line_start..header_line_end], preset) {
        bail!(
            "{}: [preset.{preset}] must be written as its own `[preset.{preset}]` header",
            path.display()
        );
    }
    let replacement = encoded_value(path, value)?;
    if let Some(item) = table.get(key) {
        let Some(item_span) = item.span() else {
            bail!(
                "{}: preset.{preset}.{key} has no source location",
                path.display()
            );
        };
        let raw = &text[item_span.clone()];
        let is_basic_string = item.as_value().is_some_and(toml_edit::Value::is_str);
        if !is_basic_string
            || !raw.starts_with('"')
            || !raw.ends_with('"')
            || raw.starts_with("\"\"\"")
            || raw.len() < 2
        {
            bail!(
                "{}: preset.{preset}.{key} must be a single-line basic string value",
                path.display()
            );
        }
        let mut updated = String::with_capacity(text.len() - raw.len() + replacement.len());
        updated.push_str(&text[..item_span.start]);
        updated.push_str(&replacement);
        updated.push_str(&text[item_span.end..]);
        let prefix = &text[..item_span.start];
        let suffix = &text[item_span.end..];
        if !(updated.starts_with(prefix) && updated.ends_with(suffix)) {
            bail!(
                "{}: the edit would change bytes outside preset.{preset}.{key}",
                path.display()
            );
        }
        let bytes = updated.into_bytes();
        verify_result(path, &original_table, &bytes, preset, key, value)?;
        return Ok(bytes);
    }
    let newline = newline_style(original);
    let last_value_line_end = table
        .iter()
        .filter(|(_, item)| item.is_value())
        .filter_map(|(_, item)| item.span())
        .map(|item_span| {
            text[item_span.end.min(text.len())..]
                .find('\n')
                .map(|index| item_span.end.min(text.len()) + index)
                .unwrap_or(text.len())
        })
        .max();
    let base_line_end = last_value_line_end.unwrap_or(header_line_end);
    let line = format!("{key} = {replacement}{newline}");
    let (updated, prefix_len, suffix_start) = if base_line_end < text.len() {
        let insert_at = base_line_end + 1;
        let mut updated = String::with_capacity(text.len() + line.len());
        updated.push_str(&text[..insert_at]);
        updated.push_str(&line);
        updated.push_str(&text[insert_at..]);
        (updated, insert_at, insert_at)
    } else {
        let mut updated = String::with_capacity(text.len() + newline.len() + line.len());
        updated.push_str(text);
        if !text.ends_with('\n') {
            updated.push_str(newline);
        }
        updated.push_str(&line);
        (updated, text.len(), text.len())
    };
    if !updated.starts_with(&text[..prefix_len.min(text.len())]) {
        bail!(
            "{}: the edit would change bytes before the new line",
            path.display()
        );
    }
    if suffix_start < text.len() && !updated.ends_with(&text[suffix_start..]) {
        bail!(
            "{}: the edit would change bytes after the new line",
            path.display()
        );
    }
    let bytes = updated.into_bytes();
    verify_result(path, &original_table, &bytes, preset, key, value)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(text: &str, key: &str, value: &str) -> anyhow::Result<String> {
        edit_preset_setting(
            Path::new("config.toml"),
            text.as_bytes(),
            "work",
            key,
            value,
        )
        .map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn replaces_only_the_value_bytes_and_keeps_comments_and_crlf() {
        let original = "default_preset = \"work\"\r\n\r\n[preset.work]\r\nprovider = \"ollama\" # keep\r\n  model =   \"old-model\"   # trailing\r\n\r\n[preset.other]\r\nmodel = \"untouched\"\r\n";
        let updated = edit(original, "model", "new-model").unwrap();
        assert_eq!(
            updated,
            "default_preset = \"work\"\r\n\r\n[preset.work]\r\nprovider = \"ollama\" # keep\r\n  model =   \"new-model\"   # trailing\r\n\r\n[preset.other]\r\nmodel = \"untouched\"\r\n"
        );
    }

    #[test]
    fn inserts_a_missing_key_after_the_last_value_line_including_comment() {
        let original =
            "[preset.work]\nprovider = \"ollama\" # keep\n\n[preset.work.sub]\nmodel = \"sub\"\n";
        let updated = edit(original, "model", "new-model").unwrap();
        assert_eq!(
            updated,
            "[preset.work]\nprovider = \"ollama\" # keep\nmodel = \"new-model\"\n\n[preset.work.sub]\nmodel = \"sub\"\n"
        );
    }

    #[test]
    fn inserts_after_the_header_when_the_table_has_no_values() {
        let original = "[preset.work] # empty\n[preset.work.sub]\nmodel = \"sub\"\n";
        let updated = edit(original, "model", "new-model").unwrap();
        assert_eq!(
            updated,
            "[preset.work] # empty\nmodel = \"new-model\"\n[preset.work.sub]\nmodel = \"sub\"\n"
        );
    }

    #[test]
    fn inserts_at_eof_without_a_newline_using_the_file_newline_style() {
        let original = "[preset.work]\r\nprovider = \"ollama\"";
        let updated = edit(original, "model", "new-model").unwrap();
        assert_eq!(
            updated,
            "[preset.work]\r\nprovider = \"ollama\"\r\nmodel = \"new-model\"\r\n"
        );
    }

    #[test]
    fn refuses_inline_tables_dotted_keys_multiline_literals_and_duplicates() {
        let cases = [
            ("preset.work.model = \"old\"\n", "model", "ok"),
            ("[preset]\nwork = { model = \"old\" }\n", "model", "ok"),
            ("[[preset.work]]\nmodel = \"old\"\n", "model", "ok"),
            ("[preset.work]\nmodel = 'old'\n", "model", "ok"),
            ("[preset.work]\nmodel = \"\"\"old\"\"\"\n", "model", "ok"),
            (
                "[preset.work]\nmodel = \"old\"\n[preset.work]\nprovider = \"ollama\"\n",
                "model",
                "ok",
            ),
            (
                "[preset.work]\nmodel = \"old\"\n[preset.work]\nprovider = \"ollama\"\n",
                "provider",
                "ollama",
            ),
        ];
        for (text, key, value) in cases {
            assert!(
                edit(text, key, value).is_err(),
                "accepted {text:?} for {key}"
            );
        }
    }

    #[test]
    fn refuses_bom_env_references_invalid_utf8_oversize_and_bad_values() {
        assert!(
            edit_preset_setting(
                Path::new("config.toml"),
                b"\xEF\xBB\xBF[preset.work]\nmodel = \"old\"\n",
                "work",
                "model",
                "new"
            )
            .is_err()
        );
        assert!(edit("[preset.work]\nmodel = \"${SECRET}\"\n", "model", "new").is_err());
        assert!(
            edit_preset_setting(
                Path::new("config.toml"),
                &[0xFF, 0xFE],
                "work",
                "model",
                "new"
            )
            .is_err()
        );
        assert!(edit("[preset.work]\nmodel = \"old\"\n", "model", "bad id").is_err());
        assert!(edit("[preset.work]\nmodel = \"old\"\n", "model", "a\"b").is_err());
        assert!(
            edit(
                "[preset.work]\nprovider = \"ollama\"\n",
                "provider",
                "other"
            )
            .is_err()
        );
        let large = format!(
            "[preset.work]\nmodel = \"old\"\n# {}",
            "x".repeat(MAX_DOTENV_BYTES)
        );
        assert!(edit(&large, "model", "new").is_err());
    }

    #[test]
    fn allow_list_covers_every_preset_provider_variant() {
        use super::super::write_config::PresetProvider;

        let allowed = allowed_provider_values();
        let mut seen = [false; 6];
        for provider in PresetProvider::ALL {
            let index = match provider {
                PresetProvider::Ollama => 0,
                PresetProvider::LmStudio => 1,
                PresetProvider::OpenAiCompatible => 2,
                PresetProvider::OpenAi => 3,
                PresetProvider::Gemini => 4,
                PresetProvider::Anthropic => 5,
            };
            assert_eq!(allowed[index], provider.as_str());
            seen[index] = true;
            let updated = edit(
                "[preset.work]\nprovider = \"ollama\"\n",
                "provider",
                provider.as_str(),
            )
            .unwrap();
            assert_eq!(
                updated,
                format!("[preset.work]\nprovider = \"{}\"\n", provider.as_str())
            );
        }
        assert!(seen.iter().all(|seen| *seen), "{seen:?}");
    }

    #[test]
    fn rejects_an_unknown_provider_with_all_six_choices_in_the_message() {
        let error = edit(
            "[preset.work]\nprovider = \"ollama\"\n",
            "provider",
            "unknown",
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(
                "`provider` must be one of ollama, lm-studio, openai-compatible, openai, gemini, or anthropic"
            ),
            "{error}"
        );
    }
}
