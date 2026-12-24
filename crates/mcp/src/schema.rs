//! Tool input schemas from the outside world use all of JSON Schema. Agents are
//! constrained to a small subset (see `models::grammar`), so schemas are
//! simplified for them and their arguments are restored before the call.
use serde_json::{json, Map, Value};

const MAX_DEPTH: usize = 4;
/// Optional arguments offered to an agent: each one costs a model time to fill
/// in. A tool without required arguments says what matters in its optional ones.
const MAX_OPTIONAL: usize = 2;
const MAX_OPTIONAL_ONLY: usize = 4;
const MAX_ITEMS: u64 = 20;

/// The schema agents see. Optional arguments may be null; anything the subset
/// cannot express is asked for as JSON text.
pub fn for_agent(raw: &Value) -> Value {
    let required = names(&raw["required"]);
    let mut props = Map::new();
    let mut order: Vec<String> = Vec::new();
    let Some(all) = raw["properties"].as_object() else {
        return json!({"type": "object", "properties": {}, "required": []});
    };
    for name in required.iter().filter(|n| all.contains_key(*n)) {
        props.insert(name.clone(), described(simple(&all[name], raw, 0), &all[name], raw));
        order.push(name.clone());
    }
    let optional = all.iter().filter(|(n, _)| !required.contains(n)).map(|(n, p)| (n, p, simple(p, raw, 0)));
    // Plain values only: nested optional settings are rarely worth a small model's effort.
    let plain = optional.filter(|(_, _, s)| s["type"] != "object" && s["type"] != "array" && s["x-json"].is_null());
    for (name, p, s) in plain.take(if order.is_empty() { MAX_OPTIONAL_ONLY } else { MAX_OPTIONAL }).collect::<Vec<_>>() {
        props.insert(name.clone(), described(json!({"anyOf": [s, {"type": "null"}]}), p, raw));
        order.push(name.clone());
    }
    json!({"type": "object", "properties": props, "required": required.iter().filter(|n| all.contains_key(*n)).collect::<Vec<_>>(), "x-agent-required": order})
}

/// An agent's arguments in the shape the tool expects: nulls for optional
/// arguments are left out, and JSON text becomes the value it stands for.
pub fn restore(args: &Value, raw: &Value) -> Value {
    let required = names(&raw["required"]);
    let mut out = Map::new();
    for (name, value) in args.as_object().into_iter().flatten() {
        let spec = resolve(&raw["properties"][name], raw);
        if value.is_null() && !required.contains(name) {
            continue;
        }
        let value = match value {
            Value::String(s) if simple(&spec, raw, 0)["x-json"] == true => serde_json::from_str(s).unwrap_or_else(|_| value.clone()),
            other => other.clone(),
        };
        out.insert(name.clone(), value);
    }
    Value::Object(out)
}

fn names(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)).collect()
}

fn described(mut schema: Value, original: &Value, root: &Value) -> Value {
    let about = original["description"].as_str().map(str::to_owned).or_else(|| resolve(original, root)["description"].as_str().map(str::to_owned));
    if let Some(about) = about {
        let clean: String = about.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
        schema["description"] = json!(clean);
    }
    schema
}

/// Follows local references ("#/$defs/Name").
fn resolve(s: &Value, root: &Value) -> Value {
    let mut s = s.clone();
    for _ in 0..8 {
        let Some(pointer) = s["$ref"].as_str().and_then(|r| r.strip_prefix('#')) else { return s };
        s = root.pointer(pointer).cloned().unwrap_or(Value::Null);
    }
    Value::Null
}

/// Asked for as JSON text because its shape is unknown or too rich.
fn as_json() -> Value {
    json!({"type": "string", "x-json": true})
}

fn simple(s: &Value, root: &Value, depth: usize) -> Value {
    let s = resolve(s, root);
    if depth > MAX_DEPTH {
        return as_json();
    }
    if let Some(c) = s.get("const") {
        return json!({"enum": [c]});
    }
    if let Some(values) = s["enum"].as_array().filter(|v| !v.is_empty() && v.len() <= 60 && v.iter().all(|x| !x.is_array() && !x.is_object())) {
        return json!({"enum": values});
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(first) = s[key].as_array().and_then(|v| v.iter().find(|x| x["type"] != "null")) {
            return simple(first, root, depth + 1);
        }
    }
    let kind = match &s["type"] {
        Value::String(t) => t.clone(),
        Value::Array(all) => all.iter().filter_map(Value::as_str).find(|t| *t != "null").unwrap_or("").to_owned(),
        _ if s["properties"].is_object() => "object".into(),
        _ => String::new(),
    };
    match kind.as_str() {
        "string" | "integer" | "number" | "boolean" => json!({"type": kind}),
        "array" if s["items"].is_object() => {
            let mut out = json!({"type": "array", "items": simple(&s["items"], root, depth + 1), "maxItems": s["maxItems"].as_u64().unwrap_or(MAX_ITEMS).clamp(1, MAX_ITEMS)});
            if s["minItems"].as_u64().is_some_and(|n| n > 0) {
                out["minItems"] = json!(1);
            }
            // JSON text inside a list could not be restored: ask for the whole list as text.
            if contains_json(&out) { as_json() } else { out }
        }
        "object" => {
            let Some(all) = s["properties"].as_object().filter(|p| !p.is_empty()) else { return as_json() };
            let mut keep: Vec<String> = names(&s["required"]).into_iter().filter(|n| all.contains_key(n)).collect();
            if keep.is_empty() {
                keep = all.keys().take(MAX_OPTIONAL_ONLY).cloned().collect();
            }
            let props: Map<String, Value> = keep.iter().map(|n| (n.clone(), simple(&all[n], root, depth + 1))).collect();
            let out = json!({"type": "object", "properties": props, "required": keep});
            if contains_json(&out) { as_json() } else { out }
        }
        _ => as_json(),
    }
}

fn contains_json(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.get("x-json").is_some_and(|x| x == true) || o.values().any(contains_json),
        Value::Array(a) => a.iter().any(contains_json),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn awkward_schemas_become_something_the_grammar_accepts() {
        let raw = json!({
            "type": "object",
            "$defs": {"Person": {"type": "object", "properties": {"email": {"type": "string", "format": "email"}, "name": {"type": ["string", "null"]}}, "required": ["email"]}},
            "properties": {
                "to": {"type": "array", "items": {"$ref": "#/$defs/Person"}},
                "subject": {"type": "string", "description": "Subject  line"},
                "headers": {"type": "object", "additionalProperties": {"type": "string"}},
                "importance": {"anyOf": [{"enum": ["low", "high"]}, {"type": "null"}]},
                "body": {},
                "max_results": {"type": "integer", "default": 10},
                "filters": {"type": "object", "properties": {"a": {"type": "string"}}}
            },
            "required": ["to", "subject", "headers", "body"]
        });
        let s = for_agent(&raw);
        models::grammar::from_schema(&s.to_string()).expect("grammar");
        assert_eq!(s["properties"]["to"]["items"]["properties"]["email"]["type"], "string");
        assert_eq!(s["properties"]["subject"]["description"], "Subject line");
        assert_eq!(s["properties"]["max_results"]["anyOf"][1]["type"], "null");
        assert!(s["properties"].get("filters").is_none(), "nested optional settings are left out");
        let sent = restore(&json!({"to": [{"email": "a@b.c"}], "subject": "12", "headers": "{\"X\":\"1\"}", "body": "plain words", "importance": null, "max_results": 5}), &raw);
        assert_eq!(sent, json!({"to": [{"email": "a@b.c"}], "subject": "12", "headers": {"X": "1"}, "body": "plain words", "max_results": 5}));
    }

    #[test]
    fn missing_and_circular_schemas_are_safe() {
        assert_eq!(for_agent(&Value::Null)["properties"], json!({}));
        let loops = json!({"type": "object", "properties": {"n": {"$ref": "#/properties/n"}}, "required": ["n"]});
        models::grammar::from_schema(&for_agent(&loops).to_string()).expect("grammar");
    }
}
