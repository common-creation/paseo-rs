//! Which MCP server and tool a Pi call runs (upstream `pi-mcp-adapter/index.ts` and
//! `resolvePiToolMcpIdentity`).

use paseo_protocol::McpToolIdentity;
use serde_json::Value;

use super::super::common::parse_mcp_tool_name;

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    let text = value[key].as_str()?.trim();
    (!text.is_empty()).then_some(text)
}

/// The name a call is shown under and the tool behind it.
///
/// Covers the proxy tools of `pi-mcp-adapter` (`mcp` for any server, `mcp__<server>` for one), its
/// direct tools, and the `mcp__<server>__<tool>` tools of Pi itself. `details` are those of the
/// result, which name what actually ran.
pub(in super::super) fn identify(
    name: String,
    args: &Value,
    details: &Value,
    servers: &[String],
) -> (String, Option<McpToolIdentity>) {
    let reported = field(details, "server")
        .zip(field(details, "tool"))
        .map(|(server, tool)| identity(server, tool));
    let is_proxy = |server: &&str| name == format!("mcp__{}", server.replace('-', "_"));
    let proxied = reported
        .iter()
        .map(|reported| reported.server.as_str())
        .chain(servers.iter().map(String::as_str))
        .find(is_proxy);
    if name == "mcp" || proxied.is_some() {
        if let Some(reported) = reported {
            return named(reported);
        }
        return requested(args, servers, proxied).unwrap_or((name, None));
    }
    let mcp = match reported {
        Some(reported) if spells(&name, &reported) => Some(reported),
        Some(reported) if reported.server == "paseo" && reported.tool == name => Some(reported),
        _ if name.starts_with("mcp__") => parse_mcp_tool_name(&name, servers),
        _ => None,
    };
    (name, mcp)
}

fn identity(server: &str, tool: &str) -> McpToolIdentity {
    McpToolIdentity {
        server: server.to_owned(),
        tool: tool.to_owned(),
    }
}

fn named(mcp: McpToolIdentity) -> (String, Option<McpToolIdentity>) {
    (format!("{}.{}", mcp.server, mcp.tool), Some(mcp))
}

fn spells(name: &str, mcp: &McpToolIdentity) -> bool {
    let flat = |text: &str| {
        let mut flat = String::new();
        for c in text.chars() {
            if c.is_ascii_alphanumeric() {
                flat.push(c);
            } else if !flat.ends_with('_') {
                flat.push('_');
            }
        }
        flat
    };
    let spelled = flat(&format!("{}_{}", mcp.server, mcp.tool));
    let name = flat(name);
    name == spelled || name.strip_prefix("mcp_") == Some(spelled.as_str())
}

/// The tool that the arguments of a proxy tool ask for.
fn requested(
    args: &Value,
    servers: &[String],
    proxied: Option<&str>,
) -> Option<(String, Option<McpToolIdentity>)> {
    let tool = field(args, "tool")?;
    let given = field(args, "server").or(proxied);
    let without_prefix = |server: &str| tool.strip_prefix(server)?.strip_prefix('_');
    if let Some(server) = given {
        // The adapter takes its prefixed name or the tool's real name, which may start the same
        // way. Only the result says which this was.
        return Some(match without_prefix(server) {
            Some(_) => (format!("{server}.{tool}"), None),
            None => named(identity(server, tool)),
        });
    }
    let mut owners = servers
        .iter()
        .filter_map(|server| Some((server, without_prefix(server)?)));
    if let (Some((server, tool)), None) = (owners.next(), owners.next()) {
        return Some(named(identity(server, tool)));
    }
    // Without a known server the first underscore only makes a readable name, not an identity.
    let (prefix, rest) = tool.split_once('_')?;
    (!prefix.is_empty()).then(|| (format!("{prefix}.{rest}"), None))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn calls_name_the_server_that_runs_them() {
        let servers = ["my-docs".to_owned(), "files".to_owned()];
        let check = |name: &str, args: Value, details: Value, expected: Value| {
            let (shown, mcp) = identify(name.to_owned(), &args, &details, &servers);
            let mcp = mcp.map(|mcp| [mcp.server, mcp.tool]);
            assert_eq!(json!([shown, mcp]), expected, "{name} {args} {details}");
        };
        let ran = |server: &str, tool: &str| json!({"server": server, "tool": tool});
        let none = || Value::Null;
        // Pi's own MCP tools and the adapter's direct ones.
        check(
            "mcp__files__read",
            none(),
            none(),
            json!(["mcp__files__read", ["files", "read"]]),
        );
        check(
            "mcp__other__read",
            none(),
            none(),
            json!(["mcp__other__read", null]),
        );
        check(
            "my_docs_find",
            none(),
            ran("my-docs", "find"),
            json!(["my_docs_find", ["my-docs", "find"]]),
        );
        check(
            "bash",
            none(),
            ran("my-docs", "find"),
            json!(["bash", null]),
        );
        check(
            "list_agents",
            none(),
            ran("paseo", "list_agents"),
            json!(["list_agents", ["paseo", "list_agents"]]),
        );
        // Its proxy tools.
        check(
            "mcp",
            json!({"tool": "files_read"}),
            none(),
            json!(["files.read", ["files", "read"]]),
        );
        check(
            "mcp",
            json!({"tool": "files_read"}),
            ran("other", "x"),
            json!(["other.x", ["other", "x"]]),
        );
        check(
            "mcp",
            json!({"tool": "a_b_c"}),
            none(),
            json!(["a.b_c", null]),
        );
        check(
            "mcp",
            json!({"search": "docs"}),
            none(),
            json!(["mcp", null]),
        );
        check(
            "mcp__my_docs",
            json!({"tool": "find"}),
            none(),
            json!(["my-docs.find", ["my-docs", "find"]]),
        );
        check(
            "mcp",
            json!({"tool": "files_read", "server": "files"}),
            none(),
            json!(["files.files_read", null]),
        );
    }
}
