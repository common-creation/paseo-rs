//! The row of a tool call as the ACP specification describes the call: by its `kind`, `rawInput`,
//! `rawOutput`, `content` and `locations` (upstream `standardToolCallDetail`).

use paseo_protocol::ToolCallDetail;
use serde_json::{Value, json};

/// The detail of `call`, the snapshot of every update so far.
pub(super) fn standard_detail(call: &Value) -> ToolCallDetail {
    let (input, output) = (&call["rawInput"], &call["rawOutput"]);
    let text = content_text(&call["content"]);
    let title = title(call);
    let location = || call["locations"][0]["path"].as_str().map(str::to_owned);
    let text_or = |keys: &[&str]| text.clone().or_else(|| string(output, keys));
    let detail = match call["kind"].as_str() {
        Some("read") => json!({
            "type": "read",
            "filePath": location()
                .or_else(|| string(input, &["path", "filePath", "file"]))
                .unwrap_or(title),
            "content": text_or(&["content", "text"]),
            "offset": number(input, &["offset", "line"]),
            "limit": number(input, &["limit"]),
        }),
        Some("edit" | "delete") => edit_detail(call, text),
        Some("search") => search_detail(call, title, text),
        Some("execute") => json!({
            "type": "shell",
            "command": shell_command(input).unwrap_or(title),
            "cwd": string(input, &["cwd"]),
            "output": text_or(&["output", "text"]),
            "exitCode": number(output, &["exitCode"]),
        }),
        Some("fetch") => json!({
            "type": "fetch",
            "url": string(input, &["url"]).unwrap_or(title),
            "prompt": string(input, &["prompt"]),
            "result": text_or(&["result", "text", "content"]),
            "code": number(output, &["status", "code"]),
        }),
        Some(kind @ ("think" | "switch_mode")) => json!({
            "type": "plain_text",
            "label": title,
            "icon": if kind == "think" { "brain" } else { "sparkles" },
            "text": text,
        }),
        _ if call["name"]
            .as_str()
            .is_some_and(|name| name.to_lowercase().contains("edit")) =>
        {
            edit_detail(call, text)
        }
        // Raw input or output is the most a client can show for a tool it does not know.
        _ if text.is_some() && input.is_null() && output.is_null() => json!({
            "type": "plain_text",
            "label": title,
            "icon": "wrench",
            "text": text,
        }),
        _ => return unknown(call),
    };
    let Value::Object(mut detail) = detail else {
        return unknown(call);
    };
    detail.retain(|_, value| !value.is_null());
    serde_json::from_value(Value::Object(detail)).unwrap_or_else(|_| unknown(call))
}

pub(super) fn title(call: &Value) -> String {
    let named = call["title"].as_str().or_else(|| call["name"].as_str());
    named.unwrap_or("Tool call").to_owned()
}

fn unknown(call: &Value) -> ToolCallDetail {
    ToolCallDetail::Unknown {
        input: call["rawInput"].clone(),
        output: call["rawOutput"].clone(),
    }
}

fn edit_detail(call: &Value, text: Option<String>) -> Value {
    let input = &call["rawInput"];
    let diff = blocks(&call["content"]).find(|block| block["type"] == "diff");
    let diff = diff.unwrap_or(&Value::Null);
    let part = |own: &str, keys: &[&str]| {
        let own = diff[own].as_str().map(str::to_owned);
        // File text is kept as written: whitespace or an empty string is the edit itself.
        own.or_else(|| {
            keys.iter()
                .find_map(|key| input[*key].as_str().map(str::to_owned))
        })
    };
    let file_path = string(diff, &["path"])
        .or_else(|| string(input, &["filePath", "path", "file"]))
        .or_else(|| call["locations"][0]["path"].as_str().map(str::to_owned))
        .unwrap_or_default();
    if call["kind"] == "delete" {
        return json!({
            "type": "edit",
            "filePath": file_path,
            "oldString": part("oldText", &["oldText"]),
            "newString": "",
            "unifiedDiff": text,
        });
    }
    json!({
        "type": "edit",
        "filePath": file_path,
        "oldString": part("oldText", &["oldString", "oldText"]),
        "newString": part("newText", &["newString", "newText"]),
        "unifiedDiff": string(input, &["unifiedDiff"]).or(text),
    })
}

fn search_detail(call: &Value, title: String, text: Option<String>) -> Value {
    let (input, output) = (&call["rawInput"], &call["rawOutput"]);
    let action = &output["action"];
    let web = matches!(
        action["type"].as_str(),
        Some("search" | "open_page" | "find_in_page")
    );
    let action = if web { action } else { &Value::Null };
    let results = web_results(call, action);
    let paths: Vec<&str> = call["locations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|location| location["path"].as_str())
        .collect();
    let mut detail = json!({
        "type": "search",
        "query": string(input, &["query", "pattern"])
            .or_else(|| string(action, &["query"]))
            .or_else(|| string(action, &["url"]))
            .unwrap_or(title),
        "toolName": if web || !results.is_empty() { "web_search" } else { "search" },
        "content": text.or_else(|| string(output, &["content", "text"])),
    });
    if !paths.is_empty() {
        detail["filePaths"] = json!(paths);
    }
    if !results.is_empty() {
        detail["webResults"] = Value::Array(results);
    }
    detail
}

fn web_results(call: &Value, action: &Value) -> Vec<Value> {
    let mut results: Vec<Value> = Vec::new();
    let mut add = |url: Option<String>, title: Option<String>| {
        let web = |url: &String| {
            let lower = url.to_ascii_lowercase();
            lower.starts_with("http://") || lower.starts_with("https://")
        };
        let Some(url) = url.filter(web) else {
            return;
        };
        if !results.iter().any(|found| found["url"] == url) {
            results.push(json!({"title": title.unwrap_or_else(|| url.clone()), "url": url}));
        }
    };
    let output = &call["rawOutput"];
    for list in [&action["sources"], &output["sources"], &output["results"]] {
        for source in list.as_array().into_iter().flatten() {
            add(string(source, &["url"]), string(source, &["title"]));
        }
    }
    for block in blocks(&call["content"]).filter(|block| block["type"] == "content") {
        let link = &block["content"];
        if link["type"] == "resource_link" {
            add(string(link, &["uri"]), string(link, &["title", "name"]));
        }
    }
    if action["type"] == "open_page" {
        add(string(action, &["url"]), None);
    }
    results
}

fn shell_command(input: &Value) -> Option<String> {
    let command = string(input, &["command"])?;
    let args = input["args"].as_array().into_iter().flatten();
    let words: Vec<&str> = std::iter::once(command.as_str())
        .chain(args.filter_map(Value::as_str))
        .collect();
    Some(words.join(" "))
}

fn content_text(content: &Value) -> Option<String> {
    let parts: Vec<&str> = blocks(content)
        .filter(|block| block["type"] == "content" && block["content"]["type"] == "text")
        .filter_map(|block| block["content"]["text"].as_str())
        .filter(|text| !text.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn blocks(content: &Value) -> impl Iterator<Item = &Value> {
    content.as_array().into_iter().flatten()
}

fn string(value: &Value, keys: &[&str]) -> Option<String> {
    let mut found = keys.iter().filter_map(|key| value[*key].as_str());
    found
        .find(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

fn number(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| value[*key].as_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_parts_the_specification_defines() {
        let text =
            |text: &str| json!({"type": "content", "content": {"type": "text", "text": text}});
        let cases = [
            (
                json!({"kind": "execute", "title": "Run", "rawInput": {"command": "ls", "args": ["-l", 1], "cwd": "/w"},
                    "rawOutput": {"exitCode": 2, "output": "raw"}, "content": [text("a"), text("b")]}),
                json!({"type": "shell", "command": "ls -l", "cwd": "/w", "output": "a\nb", "exitCode": 2.0}),
            ),
            (
                json!({"kind": "execute", "title": "make", "rawOutput": {"output": "raw"}}),
                json!({"type": "shell", "command": "make", "output": "raw"}),
            ),
            (
                json!({"kind": "read", "title": "Read", "rawInput": {"path": "/a", "line": 3, "limit": 9},
                    "locations": [{"path": "/b"}]}),
                json!({"type": "read", "filePath": "/b", "offset": 3.0, "limit": 9.0}),
            ),
            (
                json!({"kind": "edit", "rawInput": {"path": "/a", "oldString": "x", "newString": "y"},
                    "content": [{"type": "diff", "path": "/b", "oldText": "", "newText": " "}, text("done")]}),
                json!({"type": "edit", "filePath": "/b", "oldString": "", "newString": " ", "unifiedDiff": "done"}),
            ),
            (
                json!({"kind": "delete", "locations": [{"path": "/b"}], "rawInput": {"oldText": "x"}}),
                json!({"type": "edit", "filePath": "/b", "oldString": "x", "newString": ""}),
            ),
            (
                json!({"kind": "search", "title": "Find", "rawInput": {"pattern": "fn"}, "locations": [{"path": "/b"}]}),
                json!({"type": "search", "query": "fn", "toolName": "search", "filePaths": ["/b"]}),
            ),
            (
                json!({"kind": "search", "title": "Find", "rawOutput": {
                    "action": {"type": "search", "query": "rust", "sources": [{"url": "https://a"}, {"url": "ftp://b"}]},
                    "results": [{"url": "https://a", "title": "again"}, {"url": "HTTP://c", "title": "C"}]}}),
                json!({"type": "search", "query": "rust", "toolName": "web_search", "webResults": [
                    {"title": "https://a", "url": "https://a"}, {"title": "C", "url": "HTTP://c"}]}),
            ),
            (
                json!({"kind": "fetch", "title": "https://a", "rawOutput": {"status": 200, "result": "ok"}}),
                json!({"type": "fetch", "url": "https://a", "result": "ok", "code": 200.0}),
            ),
            (
                json!({"kind": "think", "title": "Plan", "content": [text("hm")]}),
                json!({"type": "plain_text", "label": "Plan", "icon": "brain", "text": "hm"}),
            ),
            (
                json!({"title": "Odd", "content": [text("hm")]}),
                json!({"type": "plain_text", "label": "Odd", "icon": "wrench", "text": "hm"}),
            ),
            (
                json!({"title": "Odd", "rawInput": {"a": 1}, "content": [text("hm")]}),
                json!({"type": "unknown", "input": {"a": 1}, "output": null}),
            ),
        ];
        for (call, expected) in cases {
            assert_eq!(json!(standard_detail(&call)), expected, "{call}");
        }
    }
}
