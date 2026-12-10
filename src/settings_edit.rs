//! Reading and changing one setting at a time, for a caller that is not the
//! Setup screen.
//!
//! The file is edited by hand as well as by Leteo, so a change here replaces the
//! text of the one value it names and leaves every other byte where it was:
//! parsing the file and writing it back would reorder, reindent and drop what
//! this version does not know, which is a cost the "a bad value costs one
//! setting" rule does not allow.

use std::path::Path;

use serde_json::{Map, Value};

use crate::files::replace as files_replace;
use crate::settings::{
    ContextSize, Interface, Settings, Voice, load, load_strict, path_in, setting_names,
};

/// One setting as a caller sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingView {
    pub key: String,
    /// What is in force: the stored answer, or what the default resolves to.
    pub value: Value,
    /// Whether somebody chose it. A value that cannot be read is not a choice.
    pub set: bool,
    /// The values the setting takes, or `None` for free text.
    pub allowed: Option<Vec<String>>,
}

/// Why a change was refused.
#[derive(Debug)]
pub enum SetError {
    /// The key is not one of the settings.
    UnknownKey { key: String, known: Vec<String> },
    /// The value is not one this setting takes.
    InvalidValue { key: String, reason: String },
    /// The file could not be read, parsed or written; nothing was changed.
    File(String),
}

impl std::fmt::Display for SetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownKey { key, known } => {
                write!(
                    formatter,
                    "{key:?} is not a setting; the settings are {}",
                    known.join(", ")
                )
            }
            Self::InvalidValue { key, reason } => write!(formatter, "{key}: {reason}"),
            Self::File(reason) => formatter.write_str(reason),
        }
    }
}

fn allowed_values(key: &str) -> Option<Vec<String>> {
    match key {
        "voice" => Some(Voice::ALL.iter().map(|v| v.as_str().to_owned()).collect()),
        "interface" | "voice_language" => Some(
            Interface::ALL
                .iter()
                .map(|language| language.as_str().to_owned())
                .collect(),
        ),
        "context_size" => Some(
            [ContextSize::Slim, ContextSize::Full, ContextSize::Deep]
                .iter()
                .map(|size| size.as_str().to_owned())
                .collect(),
        ),
        "semantic_search" => Some(vec!["true".to_owned(), "false".to_owned()]),
        _ => None,
    }
}

fn raw_fields(data_dir: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path_in(data_dir))
        .ok()
        .and_then(|body| serde_json::from_str::<Value>(&body).ok())
        .and_then(|value| match value {
            Value::Object(fields) => Some(fields),
            _ => None,
        })
        .unwrap_or_default()
}

fn view(name: &str, settings: &Settings, raw: &Map<String, Value>) -> SettingView {
    fn serialized(value: &impl serde::Serialize) -> Value {
        serde_json::to_value(value).unwrap_or_default()
    }
    let (value, set) = match name {
        "voice" => (
            serialized(&settings.voice),
            raw.get("voice")
                .filter(|value| !value.is_null())
                .is_some_and(|value| serde_json::from_value::<Voice>(value.clone()).is_ok()),
        ),
        "language" => (
            settings.language.clone().map_or(Value::Null, Value::String),
            settings
                .language
                .as_deref()
                .is_some_and(|language| !language.trim().is_empty()),
        ),
        "interface" => (
            serialized(&settings.interface()),
            settings.interface.is_some(),
        ),
        "voice_language" => (
            serialized(&settings.voice_language()),
            settings.voice_language.is_some(),
        ),
        "context_size" => (
            serialized(&settings.context_size()),
            settings.context_size.is_some(),
        ),
        _ => (
            Value::Bool(settings.semantic_search()),
            settings.semantic_search.is_some(),
        ),
    };
    SettingView {
        key: name.to_owned(),
        value,
        set,
        allowed: allowed_values(name),
    }
}

/// Every setting, with what is in force and where it came from.
pub fn describe(data_dir: impl AsRef<Path>) -> Vec<SettingView> {
    let data_dir = data_dir.as_ref();
    let settings = load(data_dir);
    let raw = raw_fields(data_dir);
    setting_names()
        .iter()
        .map(|name| view(name, &settings, &raw))
        .collect()
}

/// The value as it is written, or `Value::Null` for "back to the default".
///
/// Each key is read through the parser the Setup screen and the command line
/// use, so a spelling one accepts is accepted here and is stored as the name
/// the file would hold after Setup wrote it.
pub fn validate(key: &str, value: &Value) -> Result<Value, SetError> {
    let invalid = |reason: String| SetError::InvalidValue {
        key: key.to_owned(),
        reason,
    };
    if !setting_names().iter().any(|name| name == key) {
        return Err(SetError::UnknownKey {
            key: key.to_owned(),
            known: setting_names(),
        });
    }
    if value.is_null() {
        return Ok(Value::Null);
    }
    let text = || {
        value
            .as_str()
            .ok_or_else(|| invalid(format!("{value} is not a string")))
    };
    let named = |parsed: Option<&'static str>, kind: &str| {
        parsed
            .map(|name| Value::String(name.to_owned()))
            .ok_or_else(|| {
                invalid(format!(
                    "{value} is not a {kind}; the values are {}",
                    allowed_values(key).unwrap_or_default().join(", ")
                ))
            })
    };
    match key {
        "voice" => named(Voice::parse(text()?).map(Voice::as_str), "voice"),
        "interface" | "voice_language" => named(
            Interface::parse(text()?).map(Interface::as_str),
            "language Leteo speaks",
        ),
        "context_size" => named(
            ContextSize::parse(text()?).map(ContextSize::as_str),
            "context size",
        ),
        "semantic_search" => {
            if value.is_boolean() {
                Ok(value.clone())
            } else {
                Err(invalid(format!("{value} is not true or false")))
            }
        }
        _ => {
            let language = text()?.trim();
            Ok(if language.is_empty() {
                Value::Null
            } else {
                Value::String(language.to_owned())
            })
        }
    }
}

/// Changes one setting and reads it back.
///
/// The value is checked by [`validate`] and the file by [`load_strict`] before
/// anything is written, so a refusal changes nothing.
pub fn set(data_dir: impl AsRef<Path>, key: &str, value: &Value) -> Result<SettingView, SetError> {
    let data_dir = data_dir.as_ref();
    let written = validate(key, value)?;
    load_strict(data_dir).map_err(|error| SetError::File(error.to_string()))?;
    let path = path_in(data_dir);
    let body = match std::fs::read_to_string(&path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(SetError::File(format!("read {}: {error}", path.display()))),
    };
    let key_text = serde_json::to_string(key).unwrap_or_default();
    let value_text = serde_json::to_string(&written).unwrap_or_default();
    if let Some(replacement) =
        splice(&body, &key_text, &value_text, written.is_null()).map_err(|reason| {
            SetError::File(format!("{} was left as it is: {reason}", path.display()))
        })?
    {
        std::fs::create_dir_all(data_dir)
            .map_err(|error| SetError::File(format!("create {}: {error}", data_dir.display())))?;
        files_replace(&path, replacement.as_bytes())
            .map_err(|error| SetError::File(format!("write {}: {error}", path.display())))?;
    }
    load_strict(data_dir).map_err(|error| SetError::File(error.to_string()))?;
    let read_back = describe(data_dir)
        .into_iter()
        .find(|setting| setting.key == key)
        .ok_or_else(|| SetError::File(format!("{key} is missing after it was written")))?;
    let stored = raw_fields(data_dir)
        .get(key)
        .cloned()
        .unwrap_or(Value::Null);
    if stored != written {
        return Err(SetError::File(format!(
            "{} holds {stored} for {key} after writing {written}",
            path.display()
        )));
    }
    Ok(read_back)
}

struct Member {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
}

struct Layout {
    open: usize,
    close: usize,
    members: Vec<Member>,
}

/// The body with `key` set to `value_text`, touching nothing else, or `None`
/// when there is nothing to write: resetting a key the file does not hold.
fn splice(
    body: &str,
    key_text: &str,
    value_text: &str,
    reset: bool,
) -> Result<Option<String>, String> {
    if body.trim().is_empty() {
        if reset {
            return Ok(None);
        }
        return Ok(Some(format!("{{\n  {key_text}: {value_text}\n}}\n")));
    }
    let layout = layout(body)?;
    let key: String = serde_json::from_str(key_text).map_err(|error| error.to_string())?;
    if let Some(member) = layout.members.iter().rev().find(|member| member.key == key) {
        let mut spliced = String::with_capacity(body.len() + value_text.len());
        spliced.push_str(&body[..member.value_start]);
        spliced.push_str(value_text);
        spliced.push_str(&body[member.value_end..]);
        return Ok(Some(spliced));
    }
    if reset {
        return Ok(None);
    }
    let mut spliced = String::with_capacity(body.len() + key_text.len() + value_text.len() + 8);
    match layout.members.last() {
        Some(last) => {
            let before = &body[..last.key_start];
            let indent = &before[before.trim_end().len()..];
            spliced.push_str(&body[..last.value_end]);
            spliced.push_str(&format!(",{indent}{key_text}: {value_text}"));
            spliced.push_str(&body[last.value_end..]);
        }
        None => {
            spliced.push_str(&body[..=layout.open]);
            spliced.push_str(&format!("\n  {key_text}: {value_text}\n"));
            spliced.push_str(&body[layout.close..]);
        }
    }
    Ok(Some(spliced))
}

fn layout(body: &str) -> Result<Layout, String> {
    let bytes = body.as_bytes();
    let mut at = skip_whitespace(bytes, 0);
    if bytes.get(at) != Some(&b'{') {
        return Err("it is not a JSON object".to_owned());
    }
    let open = at;
    at += 1;
    let mut members = Vec::new();
    loop {
        at = skip_whitespace(bytes, at);
        match bytes.get(at) {
            Some(b'}') => {
                return Ok(Layout {
                    open,
                    close: at,
                    members,
                });
            }
            Some(b'"') => {
                let key_start = at;
                let key_end = string_end(bytes, at)?;
                let key: String = serde_json::from_str(&body[key_start..key_end])
                    .map_err(|error| error.to_string())?;
                at = skip_whitespace(bytes, key_end);
                if bytes.get(at) != Some(&b':') {
                    return Err("a key is not followed by a colon".to_owned());
                }
                at = skip_whitespace(bytes, at + 1);
                let value_start = at;
                let value_end = value_end(bytes, at)?;
                members.push(Member {
                    key,
                    key_start,
                    value_start,
                    value_end,
                });
                at = skip_whitespace(bytes, value_end);
                match bytes.get(at) {
                    Some(b',') => at += 1,
                    Some(b'}') => {}
                    _ => return Err("a member is not followed by a comma or a brace".to_owned()),
                }
            }
            _ => return Err("it is not laid out as a JSON object".to_owned()),
        }
    }
}

fn skip_whitespace(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

fn string_end(bytes: &[u8], start: usize) -> Result<usize, String> {
    let mut at = start + 1;
    while let Some(byte) = bytes.get(at) {
        match byte {
            b'\\' => at += 2,
            b'"' => return Ok(at + 1),
            _ => at += 1,
        }
    }
    Err("a string is never closed".to_owned())
}

fn value_end(bytes: &[u8], start: usize) -> Result<usize, String> {
    match bytes.get(start) {
        Some(b'"') => string_end(bytes, start),
        Some(b'{' | b'[') => {
            let mut depth = 0usize;
            let mut at = start;
            while let Some(byte) = bytes.get(at) {
                match byte {
                    b'"' => {
                        at = string_end(bytes, at)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(at + 1);
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
            Err("a value is never closed".to_owned())
        }
        Some(_) => {
            let mut at = start;
            while bytes.get(at).is_some_and(|byte| {
                !matches!(byte, b',' | b'}' | b']') && !byte.is_ascii_whitespace()
            }) {
                at += 1;
            }
            Ok(at)
        }
        None => Err("a key has no value".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn write(dir: &TempDir, body: &str) {
        std::fs::write(path_in(dir.path()), body).unwrap();
    }

    fn read(dir: &TempDir) -> String {
        std::fs::read_to_string(path_in(dir.path())).unwrap()
    }

    #[test]
    fn every_setting_is_described_with_where_it_came_from() {
        let dir = TempDir::new().unwrap();
        write(&dir, r#"{ "voice": "quiet", "language": "español" }"#);
        let described = describe(dir.path());
        let keys: Vec<&str> = described.iter().map(|view| view.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "voice",
                "language",
                "interface",
                "voice_language",
                "context_size",
                "semantic_search"
            ]
        );
        let by = |key: &str| described.iter().find(|view| view.key == key).unwrap();
        assert_eq!(by("voice").value, json!("quiet"));
        assert!(by("voice").set);
        assert_eq!(by("language").value, json!("español"));
        assert!(by("language").set);
        assert_eq!(by("context_size").value, json!("full"));
        assert!(!by("context_size").set, "an unset key is the default");
        assert_eq!(by("semantic_search").value, json!(true));
        assert!(!by("semantic_search").set);
        assert_eq!(
            by("context_size").allowed,
            Some(vec!["slim".into(), "full".into(), "deep".into()])
        );
        assert_eq!(by("interface").allowed.as_ref().map(Vec::len), Some(13));
        assert_eq!(by("language").allowed, None, "language is free text");
    }

    #[test]
    fn a_value_that_cannot_be_read_is_reported_as_the_default() {
        let dir = TempDir::new().unwrap();
        write(&dir, r#"{ "context_size": "slimm", "voice": "loud" }"#);
        let described = describe(dir.path());
        for key in ["context_size", "voice"] {
            let setting = described.iter().find(|view| view.key == key).unwrap();
            assert!(!setting.set, "{key} was not readable, so nobody set it");
        }
    }

    #[test]
    fn changing_one_key_leaves_every_other_byte_where_it_was() {
        let dir = TempDir::new().unwrap();
        let original = [
            "{",
            "\t\"voice\":   \"quiet\" ,",
            "\t\"future_key\": {\"a\": [1, 2,  3]},",
            "  \"context_size\" : \"slim\"",
            "}",
            "",
        ]
        .join("\n");
        let original = original.as_str();
        write(&dir, original);
        let view = set(dir.path(), "voice", &json!("all")).unwrap();
        assert_eq!(view.value, json!("all"));
        assert_eq!(
            read(&dir),
            original.replace("\"quiet\"", "\"all\""),
            "only the value's own bytes change"
        );
    }

    #[test]
    fn a_key_the_file_lacks_is_appended_in_the_files_own_layout() {
        let dir = TempDir::new().unwrap();
        let original = ["{", "\t\"voice\": \"quiet\",", "\t\"mine\": [1,2]", "}", ""].join("\n");
        write(&dir, &original);
        set(dir.path(), "context_size", &json!("deep")).unwrap();
        let expected = [
            "{",
            "\t\"voice\": \"quiet\",",
            "\t\"mine\": [1,2],",
            "\t\"context_size\": \"deep\"",
            "}",
            "",
        ]
        .join("\n");
        assert_eq!(read(&dir), expected);
    }

    #[test]
    fn a_missing_or_empty_file_is_created_with_the_one_key() {
        for body in [None, Some(""), Some("{}")] {
            let dir = TempDir::new().unwrap();
            if let Some(body) = body {
                write(&dir, body);
            }
            set(dir.path(), "semantic_search", &json!(false)).unwrap();
            let held: Value = serde_json::from_str(&read(&dir)).unwrap();
            assert_eq!(held, json!({ "semantic_search": false }), "from {body:?}");
        }
    }

    #[test]
    fn a_value_is_spelled_as_the_setup_screen_would_write_it() {
        let dir = TempDir::new().unwrap();
        set(dir.path(), "interface", &json!("es")).unwrap();
        set(dir.path(), "voice", &json!(" QUIET ")).unwrap();
        let held: Value = serde_json::from_str(&read(&dir)).unwrap();
        assert_eq!(held, json!({ "interface": "español", "voice": "quiet" }));
    }

    #[test]
    fn an_invalid_value_is_refused_and_the_file_is_untouched() {
        let dir = TempDir::new().unwrap();
        let original = "{ \"voice\": \"quiet\" }";
        write(&dir, original);
        for (key, value) in [
            ("voice", json!("loud")),
            ("voice", json!(3)),
            ("context_size", json!("huge")),
            ("interface", json!("klingon")),
            ("voice_language", json!(true)),
            ("semantic_search", json!("yes")),
            ("language", json!(["es"])),
            ("colour", json!("red")),
        ] {
            let refused = set(dir.path(), key, &value);
            assert!(
                matches!(
                    refused,
                    Err(SetError::InvalidValue { .. } | SetError::UnknownKey { .. })
                ),
                "{key}={value} should be refused: {refused:?}"
            );
            assert_eq!(read(&dir), original, "{key}={value} changed the file");
        }
    }

    #[test]
    fn a_file_that_cannot_be_parsed_is_not_rewritten() {
        let dir = TempDir::new().unwrap();
        let original = "{ \"voice\": \"quiet\", }";
        write(&dir, original);
        let refused = set(dir.path(), "context_size", &json!("deep"));
        assert!(matches!(refused, Err(SetError::File(_))), "{refused:?}");
        assert_eq!(read(&dir), original);
    }

    #[test]
    fn null_puts_a_key_back_to_its_default_and_an_absent_key_stays_absent() {
        let dir = TempDir::new().unwrap();
        write(&dir, "{ \"context_size\": \"deep\", \"mine\": 1 }");
        let view = set(dir.path(), "context_size", &Value::Null).unwrap();
        assert!(!view.set);
        assert_eq!(read(&dir), "{ \"context_size\": null, \"mine\": 1 }");
        let before = read(&dir);
        set(dir.path(), "voice", &Value::Null).unwrap();
        assert_eq!(read(&dir), before, "nothing to reset, nothing written");
    }

    #[test]
    fn a_language_is_free_text_and_a_blank_one_is_a_reset() {
        let dir = TempDir::new().unwrap();
        set(dir.path(), "language", &json!("  português do Brasil ")).unwrap();
        assert_eq!(
            load(dir.path()).language.as_deref(),
            Some("português do Brasil")
        );
        let view = set(dir.path(), "language", &json!("  ")).unwrap();
        assert!(!view.set);
    }

    #[test]
    fn the_allowed_values_cover_every_setting_the_struct_has() {
        for name in setting_names() {
            let free_text = name == "language";
            assert_eq!(
                allowed_values(&name).is_none(),
                free_text,
                "{name} is described as free text only if it is `language`"
            );
        }
    }
}
