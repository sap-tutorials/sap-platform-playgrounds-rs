//! Fast UTF-16 syntax highlighter shared across CDS, JavaScript, Python, YAML, JSON, and Shell
//! matching the exact `HighlightSpan` schema used by `abap-cloud-wasm` and `tutorials-ims`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HighlightSpan {
    pub start_utf16: usize,
    pub end_utf16: usize,
    pub kind: String,
}

fn utf16_offset_map(source: &str) -> Vec<usize> {
    let mut map = vec![0usize; source.len() + 1];
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in source.char_indices() {
        map[byte_idx] = u16_pos;
        u16_pos += ch.len_utf16();
    }
    map[source.len()] = u16_pos;
    map
}

fn push_span(spans: &mut Vec<HighlightSpan>, map: &[usize], start: usize, end: usize, kind: &str) {
    if end > start {
        spans.push(HighlightSpan {
            start_utf16: map[start],
            end_utf16: map[end],
            kind: kind.to_owned(),
        });
    }
}

pub fn highlight_generic_source(lang: &str, source: &str) -> Vec<HighlightSpan> {
    let map = utf16_offset_map(source);
    let mut spans = Vec::new();
    let bytes = source.as_bytes();
    let n = bytes.len();
    let lang = lang.to_ascii_lowercase();

    let keywords: &[&str] = match lang.as_str() {
        "cds" => &[
            "namespace",
            "using",
            "from",
            "as",
            "entity",
            "aspect",
            "type",
            "service",
            "define",
            "extend",
            "annotate",
            "with",
            "key",
            "association",
            "composition",
            "to",
            "of",
            "many",
            "one",
            "on",
            "action",
            "function",
            "returns",
            "array",
            "projection",
            "select",
            "where",
            "and",
            "or",
            "not",
            "default",
            "null",
            "true",
            "false",
            "enum",
            "event",
            "view",
        ],
        "js" | "javascript" | "ts" | "typescript" => &[
            "const",
            "let",
            "var",
            "function",
            "async",
            "await",
            "return",
            "if",
            "else",
            "for",
            "of",
            "in",
            "while",
            "try",
            "catch",
            "finally",
            "throw",
            "new",
            "class",
            "extends",
            "import",
            "export",
            "default",
            "from",
            "this",
            "true",
            "false",
            "null",
            "undefined",
            "module",
            "exports",
            "require",
        ],
        "py" | "python" => &[
            "def", "class", "return", "if", "elif", "else", "for", "in", "while", "break",
            "continue", "pass", "import", "from", "as", "with", "try", "except", "finally",
            "raise", "and", "or", "not", "is", "lambda", "yield", "True", "False", "None", "self",
        ],
        "yaml" | "yml" => &["true", "false", "null", "yes", "no"],
        "json" => &["true", "false", "null"],
        "sh" | "bash" | "shell" | "console" | "cli" => &[
            "btp",
            "cf",
            "cds",
            "mbt",
            "curl",
            "create",
            "assign",
            "get",
            "list",
            "delete",
            "push",
            "deploy",
            "bind-service",
            "create-service",
            "env",
            "routes",
            "apps",
            "services",
            "target",
            "login",
            "logs",
            "build",
            "watch",
            "compile",
        ],
        _ => &[],
    };

    let types: &[&str] = match lang.as_str() {
        "cds" => &[
            "UUID",
            "Boolean",
            "Integer",
            "Integer64",
            "Decimal",
            "Double",
            "Date",
            "Time",
            "DateTime",
            "Timestamp",
            "String",
            "LargeString",
            "Binary",
            "LargeBinary",
            "cuid",
            "managed",
            "Currency",
            "Country",
            "Language",
        ],
        "py" | "python" => &[
            "int",
            "float",
            "str",
            "bool",
            "list",
            "dict",
            "tuple",
            "set",
            "Exception",
            "ValueError",
            "KeyError",
            "TypeError",
            "ConnectionContext",
            "DataFrame",
        ],
        "js" | "javascript" | "ts" | "typescript" => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "cds",
            "JSON",
            "Math",
            "Object",
            "Array",
            "Promise",
            "ApplicationService",
        ],
        _ => &[],
    };

    let is_hash_comment = matches!(
        lang.as_str(),
        "py" | "python" | "yaml" | "yml" | "sh" | "bash" | "shell" | "console" | "cli"
    );
    let is_slash_comment = matches!(
        lang.as_str(),
        "cds" | "js" | "javascript" | "ts" | "typescript"
    );

    let mut i = 0;
    while i < n {
        let b = bytes[i];
        // Line comments
        if is_hash_comment && b == b'#' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            push_span(&mut spans, &map, start, i, "comment");
            continue;
        }
        if is_slash_comment && b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            push_span(&mut spans, &map, start, i, "comment");
            continue;
        }
        if is_slash_comment && b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            push_span(&mut spans, &map, start, i, "comment");
            continue;
        }
        // Annotations / decorators (`@requires`, `@UI.LineItem`, `@app.route`)
        if b == b'@' && i + 1 < n && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_') {
            let start = i;
            i += 1;
            while i < n
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            push_span(&mut spans, &map, start, i, "annotation");
            continue;
        }
        // Strings
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' && quote != b'`' {
                    break;
                }
                i += 1;
            }
            let kind = if (lang == "json" || lang == "yaml" || lang == "yml")
                && i < n
                && bytes[i..].iter().find(|c| !c.is_ascii_whitespace()) == Some(&b':')
            {
                "definition"
            } else {
                "string"
            };
            push_span(&mut spans, &map, start, i, kind);
            continue;
        }
        // Numbers
        if b.is_ascii_digit() {
            let start = i;
            while i < n && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            push_span(&mut spans, &map, start, i, "number");
            continue;
        }
        // Identifiers
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                if bytes[i] == b'-'
                    && !matches!(
                        lang.as_str(),
                        "yaml" | "yml" | "sh" | "bash" | "shell" | "console" | "cli"
                    )
                {
                    break;
                }
                i += 1;
            }
            let word = &source[start..i];
            if (lang == "yaml" || lang == "yml") && i < n && bytes[i] == b':' {
                push_span(&mut spans, &map, start, i, "definition");
            } else if keywords.iter().any(|k| {
                if lang == "cds" {
                    k.eq_ignore_ascii_case(word)
                } else {
                    *k == word
                }
            }) {
                push_span(&mut spans, &map, start, i, "keyword");
            } else if types.contains(&word) {
                push_span(&mut spans, &map, start, i, "type");
            } else if i < n && bytes[i] == b'(' {
                push_span(&mut spans, &map, start, i, "function");
            }
            continue;
        }
        // Advance safely by UTF-8 char
        let ch = source[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
    }

    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_cds_annotations_and_keywords() {
        let spans =
            highlight_generic_source("cds", "@requires: 'admin'\nentity Books { key ID : UUID; }");
        assert!(spans.iter().any(|s| s.kind == "annotation"));
        assert!(spans.iter().any(|s| s.kind == "keyword"));
        assert!(spans.iter().any(|s| s.kind == "type"));
    }
}
