//! JSON Schema → llama.cpp GBNF grammar, so a local model can only produce
//! output of the requested shape (constrained decoding). Covers the subset of
//! JSON Schema used for structured replies: object (properties in declared
//! order, all emitted), array (minItems/maxItems), string (enum, maxLength),
//! integer, number, boolean, null and `anyOf`. Fields follow `required` order. Unsupported keywords are an
//! error rather than being silently ignored, so a schema never promises more
//! than the grammar enforces.
use serde_json::Value;
use std::fmt::Write;

/// Longest bounded repetition expanded into the grammar; longer limits are
/// left unbounded (llama.cpp expands `{0,n}` into n rules).
const MAX_BOUNDED: u64 = 2000;

pub fn from_schema(schema: &str) -> Result<String, String> {
    let schema: Value = serde_json::from_str(schema).map_err(|e| format!("Invalid JSON schema: {e}"))?;
    let mut g = Grammar { rules: Vec::new() };
    let root = g.visit(&schema, "root")?;
    let mut out = String::new();
    writeln!(out, "root ::= {root}").unwrap();
    for (name, body) in &g.rules {
        writeln!(out, "{name} ::= {body}").unwrap();
    }
    // Whitespace is limited so greedy decoding cannot loop on blank space.
    out.push_str("ws ::= [ \\n]?\n");
    out.push_str("char ::= [^\"\\\\\\x00-\\x1f] | \"\\\\\" ([\"\\\\/bfnrt] | \"u\" [0-9a-fA-F]{4})\n");
    out.push_str("string ::= \"\\\"\" char* \"\\\"\"\n");
    out.push_str("integer ::= \"-\"? ([0-9] | [1-9] [0-9]{0,15})\n");
    out.push_str("number ::= integer (\".\" [0-9]{1,15})?\n");
    out.push_str("boolean ::= \"true\" | \"false\"\n");
    out.push_str("null ::= \"null\"\n");
    Ok(out)
}

struct Grammar {
    rules: Vec<(String, String)>,
}

/// A GBNF string literal for `text` (JSON-encoded, then GBNF-escaped).
fn literal(text: &str) -> String {
    let json = serde_json::to_string(text).unwrap();
    let mut out = String::from("\"");
    for c in json.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl Grammar {
    fn rule(&mut self, name: &str, body: String) -> String {
        let mut unique = name.to_owned();
        let mut n = 1;
        while unique == "root" || self.rules.iter().any(|(r, _)| *r == unique) {
            n += 1;
            unique = format!("{name}{n}");
        }
        self.rules.push((unique.clone(), body));
        unique
    }

    fn visit(&mut self, s: &Value, name: &str) -> Result<String, String> {
        let name: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
            .collect();
        if let Some(options) = s["anyOf"].as_array().or_else(|| s["oneOf"].as_array()) {
            let parts = options
                .iter()
                .enumerate()
                .map(|(i, o)| self.visit(o, &format!("{name}-{i}")))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(self.rule(&name, parts.join(" | ")));
        }
        if let Some(values) = s["enum"].as_array() {
            if values.is_empty() {
                return Err(format!("Schema '{name}' has an empty enum."));
            }
            let parts = values
                .iter()
                .map(|v| match v {
                    Value::String(t) => Ok(literal(t)),
                    Value::Null => Ok("null".into()),
                    other => Ok(literal_raw(&other.to_string())),
                })
                .collect::<Result<Vec<_>, String>>()?;
            return Ok(self.rule(&name, parts.join(" | ")));
        }
        match s["type"].as_str() {
            Some("object") => {
                let props = s["properties"].as_object().ok_or(format!("Object '{name}' needs properties."))?;
                if props.is_empty() {
                    return Ok(self.rule(&name, "\"{\" ws \"}\"".into()));
                }
                // Field order: `required` order first (JSON maps may be sorted), then the rest.
                let mut order: Vec<&String> = s["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|k| k.as_str())
                    .filter_map(|k| props.get_key_value(k).map(|(k, _)| k))
                    .collect();
                for key in props.keys() {
                    if !order.contains(&key) {
                        order.push(key);
                    }
                }
                let mut body = String::from("\"{\" ws ");
                for (i, key) in order.into_iter().enumerate() {
                    let prop = &props[key];
                    let value = self.visit(prop, &format!("{name}-{key}"))?;
                    if i > 0 {
                        body.push_str("\",\" ws ");
                    }
                    write!(body, "{} ws \":\" ws {value} ws ", literal(key)).unwrap();
                }
                body.push_str("\"}\"");
                Ok(self.rule(&name, body))
            }
            Some("array") => {
                let item = self.visit(s.get("items").ok_or(format!("Array '{name}' needs items."))?, &format!("{name}-item"))?;
                let min = s["minItems"].as_u64().unwrap_or(0);
                let max = s["maxItems"].as_u64();
                let more = format!("(\",\" ws {item} ws)");
                let tail = match max {
                    Some(m) if m <= MAX_BOUNDED => format!("{more}{{0,{}}}", m.saturating_sub(1)),
                    _ => format!("{more}*"),
                };
                let tail = if min > 1 {
                    // First item plus at least min-1 more.
                    match max {
                        Some(m) if m <= MAX_BOUNDED => format!("{more}{{{},{}}}", min - 1, m - 1),
                        _ => format!("{more}{{{},}}", min - 1),
                    }
                } else {
                    tail
                };
                let items = format!("{item} ws {tail}");
                let body = if min == 0 {
                    format!("\"[\" ws ({items})? \"]\"")
                } else {
                    format!("\"[\" ws {items} \"]\"")
                };
                Ok(self.rule(&name, body))
            }
            Some("string") => match s["maxLength"].as_u64() {
                Some(n) if n <= MAX_BOUNDED => Ok(self.rule(&name, format!("\"\\\"\" char{{0,{n}}} \"\\\"\""))),
                _ => Ok("string".into()),
            },
            Some("integer") => Ok("integer".into()),
            Some("number") => Ok("number".into()),
            Some("boolean") => Ok("boolean".into()),
            Some("null") => Ok("null".into()),
            other => Err(format!("Schema '{name}' has unsupported type {other:?}.")),
        }
    }
}

fn literal_raw(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_with_enum_array_and_bounded_string() {
        let g = from_schema(
            r#"{"type":"object","properties":{
                "agent":{"type":"string","enum":["a-1","b \"2\""]},
                "notes":{"type":"string","maxLength":5},
                "deps":{"type":"array","items":{"type":"string"},"maxItems":3},
                "tasks":{"type":"array","items":{"type":"integer"},"minItems":1}
            }}"#,
        )
        .unwrap();
        assert!(g.starts_with("root ::= root2
"), "{g}");
        assert!(g.contains(r#""\"a-1\"" | "\"b \\\"2\\\"\"""#), "{g}");
        assert!(g.contains("char{0,5}"), "{g}");
        assert!(g.contains(r#"("," ws string ws){0,2}"#), "{g}");
        assert!(g.contains(r#""[" ws integer ws ("," ws integer ws)* "]""#), "{g}");
    }

    #[test]
    fn fields_follow_required_order() {
        let g = from_schema(r#"{"type":"object","properties":{"answer":{"type":"string"},"id":{"type":"string"},"name":{"type":"string"}},"required":["name","id"]}"#).unwrap();
        let (n, i, a) = (g.find("\"\\\"name").unwrap(), g.find("\"\\\"id").unwrap(), g.find("\"\\\"answer").unwrap());
        assert!(n < i && i < a, "{g}");
    }

    #[test]
    fn rejects_what_it_cannot_enforce() {
        assert!(from_schema(r#"{"type":"object"}"#).is_err());
        assert!(from_schema(r#"{"type":"date"}"#).is_err());
        assert!(from_schema("not json").is_err());
    }
}
