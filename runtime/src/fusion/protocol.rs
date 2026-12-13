//! Bounded structured results from providers, ported from `fusion_protocol.py`.

use super::{
    Fail,
    git::{MAX_FILE, check_path, protected, scope_conflict},
};
use regex::Regex;
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, sync::LazyLock};

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?mi)-----BEGIN .*PRIVATE KEY-----|\bsk-[A-Za-z0-9_-]{16,}|\bgh[pousr]_[A-Za-z0-9]{30,}|\bgithub_pat_[A-Za-z0-9_]{30,}|\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|\beyJ[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{16,}|^\s*(?:api[_-]?key|access[_-]?token|password|secret)\s*[:=]")
        .expect("valid pattern")
});

pub fn secret(text: &str) -> bool {
    SECRET.is_match(text)
}

pub fn encode(value: &Value) -> String {
    value.to_string()
}

fn object(properties: &[(&str, Value)]) -> Value {
    let required: Vec<&str> = properties.iter().map(|p| p.0).collect();
    let properties: Map<String, Value> = properties
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    json!({"type": "object", "additionalProperties": false, "properties": properties,
           "required": required})
}

fn string() -> Value {
    json!({"type": "string"})
}

fn array(items: Value) -> Value {
    json!({"type": "array", "items": items})
}

fn strings() -> Value {
    array(string())
}

pub fn plan_schema() -> Value {
    object(&[(
        "tasks",
        array(object(&[
            ("id", string()),
            ("objective", string()),
            ("files", strings()),
            ("depends_on", strings()),
        ])),
    )])
}

pub fn handoff_schema() -> Value {
    let pair = |a, b| object(&[(a, string()), (b, string())]);
    object(&[
        ("summary", string()),
        (
            "edits",
            array(object(&[
                ("path", string()),
                ("action", string()),
                ("text", string()),
            ])),
        ),
        ("findings", strings()),
        ("evidence", array(pair("path", "quote"))),
        ("blockers", strings()),
        ("next_action", string()),
        (
            "help_request",
            object(&[("objective", string()), ("files", strings())]),
        ),
    ])
}

pub fn plan_report_schema() -> Value {
    object(&[
        ("summary", string()),
        ("plan", strings()),
        ("needs_changes", json!({"type": "boolean"})),
        ("blockers", strings()),
    ])
}

pub fn result_schema() -> Value {
    object(&[
        ("summary", string()),
        ("findings", strings()),
        ("blockers", strings()),
        ("next_action", string()),
    ])
}

pub fn summary_schema() -> Value {
    object(&[("summary", string())])
}

pub fn review_schema() -> Value {
    let fields = [
        "path",
        "symbol",
        "problem",
        "quote",
        "severity",
        "resolution",
        "verification",
    ]
    .map(|f| (f, string()));
    object(&[("findings", array(object(&fields)))])
}

/// Deserializes JSON while refusing duplicate object keys.
struct Unique;

impl<'de> DeserializeSeed<'de> for Unique {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Unique {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(Unique)? {
            items.push(item);
        }
        Ok(items.into())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some(key) = access.next_key::<String>()? {
            if map.insert(key, access.next_value_seed(Unique)?).is_some() {
                return Err(serde::de::Error::custom("Duplicate structured result keys"));
            }
        }
        Ok(map.into())
    }
}

fn conforms(value: &Value, spec: &Value) -> Result<(), Fail> {
    let fail = |m: &str| Err(Fail::Invalid(m.into()));
    match spec["type"].as_str() {
        Some("object") => {
            let properties = spec["properties"].as_object();
            let (Some(map), Some(properties)) = (value.as_object(), properties) else {
                return fail("Invalid structured object keys");
            };
            if map.len() != properties.len() || properties.keys().any(|k| !map.contains_key(k)) {
                return fail("Invalid structured object keys");
            }
            properties
                .iter()
                .try_for_each(|(k, s)| conforms(&map[k], s))
        }
        Some("array") => match value.as_array() {
            Some(items) => items.iter().try_for_each(|x| conforms(x, &spec["items"])),
            None => fail("Expected array"),
        },
        Some("boolean") if value.is_boolean() => Ok(()),
        Some("boolean") => fail("Expected boolean"),
        _ if value.is_string() => Ok(()),
        _ => fail("Expected string"),
    }
}

fn contains_secret(value: &Value) -> bool {
    match value {
        Value::String(text) => secret(text),
        Value::Array(items) => items.iter().any(contains_secret),
        Value::Object(map) => map.values().any(contains_secret),
        _ => false,
    }
}

pub fn decode(text: &str, spec: &Value) -> Result<Value, Fail> {
    let malformed =
        || Fail::Invalid("Malformed, oversized, or credential-like structured response".into());
    if text.len() > 260_000 || secret(text) {
        return Err(malformed());
    }
    let mut parser = serde_json::Deserializer::from_str(text);
    let value = Unique.deserialize(&mut parser).map_err(|_| malformed())?;
    parser.end().map_err(|_| malformed())?;
    conforms(&value, spec)?;
    if contains_secret(&value) {
        return Err(Fail::Invalid("Credential-like structured result".into()));
    }
    Ok(value)
}

pub fn text_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn length(value: &Value) -> usize {
    value.as_str().map_or(0, |s| s.chars().count())
}

/// Validates a task graph: bounded, acyclic, with exclusive and authorized file ownership.
pub fn graph(data: &Value, files: &[String], rules: &[String]) -> Result<Vec<Value>, Fail> {
    conforms(data, &plan_schema())?;
    let nodes = data["tasks"].as_array().cloned().unwrap_or_default();
    static ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_-]{0,31}$").expect("valid pattern"));
    let sized = |n: &Value| {
        let id = n["id"].as_str().unwrap_or("");
        let objective = n["objective"].as_str().unwrap_or("");
        ID.is_match(id)
            && !["plan", "summary", "help", "repair"].contains(&id)
            && (1..=900).contains(&objective.chars().count())
            && !secret(objective)
            && n["files"].as_array().map_or(0, Vec::len) <= 16
            && n["depends_on"].as_array().map_or(0, Vec::len) <= 5
    };
    if !(1..=6).contains(&nodes.len()) || !nodes.iter().all(sized) {
        return Err(Fail::Invalid(
            "Task graph exceeds its size or identifier policy".into(),
        ));
    }
    let ids: BTreeSet<&str> = nodes.iter().filter_map(|n| n["id"].as_str()).collect();
    if ids.len() != nodes.len() {
        return Err(Fail::Invalid("Duplicate subtask ID".into()));
    }
    let mut claimed: Vec<String> = Vec::new();
    for node in &nodes {
        if text_list(&node["depends_on"])
            .iter()
            .any(|d| !ids.contains(d.as_str()))
        {
            return Err(Fail::Invalid("Unknown subtask dependency".into()));
        }
        for path in text_list(&node["files"]) {
            check_path(&path)?;
            if !files.contains(&path)
                || claimed.iter().any(|p| scope_conflict(&path, p))
                || protected(&path, rules)
            {
                return Err(Fail::Invalid(
                    "Task graph has overlapping or unauthorized file ownership".into(),
                ));
            }
            claimed.push(path);
        }
    }
    let mut complete: BTreeSet<&str> = BTreeSet::new();
    loop {
        let ready: BTreeSet<&str> = nodes
            .iter()
            .filter(|n| {
                text_list(&n["depends_on"])
                    .iter()
                    .all(|d| complete.contains(d.as_str()))
            })
            .filter_map(|n| n["id"].as_str())
            .collect();
        if ready == complete {
            break;
        }
        complete = ready;
    }
    if complete != ids {
        return Err(Fail::Invalid("Task graph has a dependency cycle".into()));
    }
    Ok(nodes)
}

/// A worker's result: owned edits only, with evidence reduced to quotes that really occur.
pub fn handoff(text: &str, node: &Value, source: &Map<String, Value>) -> Result<Value, Fail> {
    let mut data = decode(text, &handoff_schema())?;
    let files = text_list(&node["files"]);
    let long = |key: &str| {
        data[key]
            .as_array()
            .is_some_and(|a| a.len() > 8 || a.iter().any(|x| length(x) > 400))
    };
    let count = |key: &str| data[key].as_array().map_or(0, Vec::len);
    if length(&data["summary"]) > 1300
        || length(&data["next_action"]) > 600
        || long("findings")
        || long("blockers")
        || count("edits") > files.len()
        || count("evidence") > 8
    {
        return Err(Fail::Invalid("Handoff exceeds field limits".into()));
    }
    let (mut edits, mut seen) = (Vec::new(), BTreeSet::new());
    for edit in data["edits"].as_array().into_iter().flatten() {
        let path = edit["path"].as_str().unwrap_or("");
        let action = edit["action"].as_str().unwrap_or("");
        let content = edit["text"].as_str().unwrap_or("");
        if !files.iter().any(|f| f == path)
            || !seen.insert(path.to_owned())
            || !["write", "delete"].contains(&action)
            || (action == "delete" && !content.is_empty())
            || content.contains('\0')
            || content.len() > MAX_FILE
            || secret(content)
        {
            return Err(Fail::Invalid(
                "Unowned, duplicate, or invalid edit proposal".into(),
            ));
        }
        edits.push(json!({"path": path, "text": (action == "write").then_some(content)}));
    }
    let mut evidence = Vec::new();
    for item in data["evidence"].as_array().into_iter().flatten() {
        let quote = item["quote"].as_str().unwrap_or("");
        let Some(record) = source.get(item["path"].as_str().unwrap_or("")) else {
            continue;
        };
        let excerpts = record["excerpts"].as_array().into_iter().flatten();
        let quoted = std::iter::once(&record["text"])
            .chain(excerpts.map(|p| &p["text"]))
            .any(|part| part.as_str().unwrap_or("").contains(quote));
        if (1..=500).contains(&quote.chars().count()) && quoted {
            let mut item = item.clone();
            for key in ["blob", "sha256"] {
                if let Some(value) = record.get(key) {
                    item[key] = value.clone();
                }
            }
            evidence.push(item);
        }
    }
    let help = &data["help_request"];
    let objective = length(&help["objective"]);
    let wanted = text_list(&help["files"]);
    if objective > 600
        || wanted.len() > 2
        || wanted.iter().any(|f| !source.contains_key(f))
        || (objective > 0 && count("blockers") == 0)
        || (objective == 0 && !wanted.is_empty())
    {
        return Err(Fail::Invalid("Invalid delegation request".into()));
    }
    data["edits"] = edits.into();
    data["evidence"] = evidence.into();
    Ok(data)
}

pub fn review_findings(text: &str, source: &Map<String, Value>) -> Result<Value, Fail> {
    let data = decode(text, &review_schema())?;
    let findings = data["findings"].as_array().cloned().unwrap_or_default();
    if findings.len() > 8 {
        return Err(Fail::Invalid("Too many review findings".into()));
    }
    static SYMBOL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\w.:-]{1,120}$").expect("valid pattern"));
    let (mut accepted, mut seen) = (Vec::new(), BTreeSet::new());
    for finding in &findings {
        let field = |key: &str| finding[key].as_str().unwrap_or("");
        let (path, symbol, quote) = (field("path"), field("symbol"), field("quote"));
        let content = source
            .get(path)
            .and_then(|s| s["text"].as_str())
            .unwrap_or("");
        let bounded = ["problem", "quote", "resolution", "verification"]
            .iter()
            .all(|k| (1..=500).contains(&field(k).trim().chars().count()));
        let identity = (path.to_owned(), symbol.to_owned(), quote.to_owned());
        if seen.contains(&identity)
            || !SYMBOL.is_match(symbol)
            || !bounded
            || !["low", "medium", "high", "critical"].contains(&field("severity"))
            || !content.contains(quote)
            || !content.contains(symbol)
        {
            continue;
        }
        seen.insert(identity);
        let mut finding = finding.clone();
        finding["blob"] = source.get(path).map_or(Value::Null, |s| s["blob"].clone());
        accepted.push(finding);
    }
    let rejected = findings.len() - accepted.len();
    Ok(json!({"findings": accepted, "rejected": rejected}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_keys_secrets_and_extra_fields_are_refused() {
        let spec = summary_schema();
        assert!(decode(r#"{"summary":"ok"}"#, &spec).is_ok());
        for bad in [
            r#"{"summary":"a","summary":"b"}"#,
            r#"{"summary":"a","more":1}"#,
            r#"{"summary":"sk-abcdefghijklmnopqrstuvwx"}"#,
            r#"{"summary":"a"} {}"#,
        ] {
            assert!(decode(bad, &spec).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_graph_needs_exclusive_owned_files_and_no_cycle() {
        let node = |id: &str, file: &str, dep: &[&str]| json!({"id": id, "objective": "o", "files": [file], "depends_on": dep});
        let files = ["a.py".to_owned(), "b.py".to_owned()];
        let check = |nodes: Value| graph(&json!({"tasks": nodes}), &files, &[]);
        assert!(check(json!([node("a", "a.py", &[]), node("b", "b.py", &["a"])])).is_ok());
        assert!(check(json!([node("a", "a.py", &[]), node("b", "a.py", &[])])).is_err());
        assert!(
            check(json!([
                node("a", "a.py", &["b"]),
                node("b", "b.py", &["a"])
            ]))
            .is_err()
        );
        assert!(check(json!([node("a", "c.py", &[])])).is_err());
    }
}
