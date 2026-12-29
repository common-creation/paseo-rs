//! Paseo's own tools as native tools of a Pi session. Pi's extension registers them and asks for
//! each call over HTTP on this machine (upstream `pi/host-tools.ts`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use paseo_protocol::McpToolIdentity;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::net::{TcpListener, TcpStream};

use super::super::bridge_http::{
    Answer, Request, hung_up, read_request, refusal, respond, url_decode,
};
use super::super::common::{is_paseo_mcp, new_id};
use super::super::mcp_client::{McpConnection, McpServer};
use super::super::session::ProviderLaunchSpec;

const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
/// The tools that the model always sees. It discovers the others when it needs them.
const DIRECT: &[&str] = &["speak"];

/// The rest of the extension, which reads `paseoToolsConfig` (upstream
/// `renderPiPaseoToolsExtensionBridge`).
const EXTENSION: &str = include_str!("paseo_tools.js");

pub(super) struct PaseoTools {
    connection: Arc<McpConnection>,
    /// What the extension knows, with the address and the token of the session.
    config: Value,
    task: tokio::task::JoinHandle<()>,
}

impl PaseoTools {
    /// Takes Paseo's own server out of `spec` and offers its tools. An agent still works without
    /// them.
    pub(super) async fn start(spec: &mut ProviderLaunchSpec) -> Result<Option<Self>, String> {
        let own = spec
            .mcp_servers
            .iter()
            .find(|(_, config)| is_paseo_mcp(config))
            .map(|(name, _)| name.clone());
        let Some((name, config)) = own.and_then(|name| spec.mcp_servers.remove_entry(&name)) else {
            return Ok(None);
        };
        let server = McpServer {
            name,
            config,
            cwd: spec.cwd.clone(),
            env: spec.env.clone(),
            wrap: spec.launch_wrap.clone(),
            client_name: "paseo-pi",
        };
        let connection = match McpConnection::connect(server).await {
            Ok(connection) => Arc::new(connection),
            Err(error) => {
                eprintln!("Pi has no Paseo tools: {error}");
                return Ok(None);
            }
        };
        if connection.tools.is_empty() {
            connection.close().await;
            return Ok(None);
        }
        let failed = |error: std::io::Error| format!("The Paseo tool bridge cannot start: {error}");
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        let token = format!("{}{}", new_id(), new_id());
        let config = json!({
            "baseUrl": format!("http://127.0.0.1:{port}"),
            "token": token,
            "namespace": {
                "name": "paseo",
                "description": "Paseo agents, workspaces, terminals, schedules, browser, and host tools",
            },
            "tools": definitions(&connection),
        });
        let task = tokio::spawn({
            let connection = connection.clone();
            async move {
                // The calls end with the listener.
                let mut calls = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        accepted = listener.accept() => match accepted {
                            Ok((stream, _)) => {
                                calls.spawn(serve(connection.clone(), token.clone(), stream));
                            }
                            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                        },
                        Some(_) = calls.join_next() => {}
                    }
                }
            }
        });
        Ok(Some(Self {
            connection,
            config,
            task,
        }))
    }

    /// The part of Pi's extension that registers the tools.
    pub(super) fn extension(&self) -> String {
        format!("  const paseoToolsConfig = {};\n{EXTENSION}", self.config)
    }

    /// The tool behind each name Pi uses.
    pub(super) fn identities(&self) -> HashMap<String, McpToolIdentity> {
        let tools = self.connection.tools.iter();
        tools
            .map(|tool| {
                let identity = McpToolIdentity {
                    server: "paseo".to_owned(),
                    tool: tool.name.clone(),
                };
                (tool.name.clone(), identity)
            })
            .collect()
    }

    pub(super) async fn close(self) {
        self.task.abort();
        self.connection.close().await;
    }
}

impl Drop for PaseoTools {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Upstream `serializePiPaseoTools`.
fn definitions(connection: &McpConnection) -> Vec<Value> {
    let tools = connection.tools.iter();
    tools
        .map(|tool| {
            let mut parameters = tool.input_schema.clone();
            if !parameters.is_object() {
                parameters = json!({});
            }
            for (key, default) in [("type", json!("object")), ("properties", json!({}))] {
                if parameters[key].is_null() {
                    parameters[key] = default;
                }
            }
            // An empty schema leaves the result to be read as it comes.
            let mut output = tool.output_schema.clone();
            if output.is_null() {
                output = json!({});
            }
            if tool.name == "browser_screenshot" {
                describe_image(&mut output);
            }
            let direct = DIRECT.contains(&tool.name.as_str());
            json!({
                "name": tool.name,
                "label": tool.title.as_ref().unwrap_or(&tool.name),
                "description": tool.description,
                "parameters": parameters,
                "outputSchema": output,
                "exposure": if direct { "direct" } else { "deferred" },
            })
        })
        .collect()
}

async fn serve(connection: Arc<McpConnection>, token: String, stream: TcpStream) {
    let mut stream = BufReader::new(stream);
    let (status, body) = match read_request(&mut stream, MAX_REQUEST_BYTES).await {
        Ok(request) if request.token.as_ref() != Some(&token) => refusal(401, "Unauthorized"),
        Ok(request) => answer(&connection, &request, &mut stream).await,
        Err(answer) => answer,
    };
    respond(stream, status, &body).await;
}

async fn answer(
    connection: &McpConnection,
    request: &Request,
    stream: &mut BufReader<TcpStream>,
) -> Answer {
    let name = request.path.strip_prefix("/tools/");
    let Some(name) = name.filter(|name| request.method == "POST" && !name.contains('/')) else {
        return refusal(404, "Not found");
    };
    let name = url_decode(name);
    if !connection.tools.iter().any(|tool| tool.name == name) {
        return refusal(404, format!("Paseo tool not found: {name}"));
    }
    // Pi hangs up when the user stops the turn.
    let stop = std::pin::pin!(hung_up(stream, "Pi tool request was aborted"));
    match connection.call_tool(&name, &request.body, stop).await {
        Ok(mut result) => {
            if name == "browser_screenshot" {
                show_image(&mut result);
            }
            (200, result)
        }
        Err(error) => refusal(500, error),
    }
}

/// Scripts only see the structured content of a screenshot (upstream
/// `projectBrowserScreenshotStructuredContent`).
fn show_image(result: &mut Value) {
    if result["isError"] == true || result["structuredContent"]["ok"] != true {
        return;
    }
    let mut content = result["content"].as_array().into_iter().flatten();
    let image = content.find(|block| {
        block["type"] == "image"
            && block["mimeType"] == "image/png"
            && block["data"].as_str().is_some_and(|data| !data.is_empty())
    });
    if let Some(image) = image.cloned() {
        result["structuredContent"]["image"] = image;
    }
}

/// What [`show_image`] adds to a screenshot that worked.
fn describe_image(schema: &mut Value) {
    let outcomes = schema["oneOf"].as_array_mut().into_iter().flatten();
    for outcome in outcomes.filter(|outcome| outcome["properties"]["ok"]["const"] == true) {
        outcome["properties"]["image"] = json!({
            "type": "object",
            "properties": {
                "type": {"type": "string", "const": "image"},
                "data": {"type": "string", "minLength": 1},
                "mimeType": {"type": "string", "const": "image/png"},
            },
            "required": ["type", "data", "mimeType"],
        });
        if let Some(required) = outcome["required"].as_array_mut() {
            required.push(json!("image"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screenshot_shows_its_image_to_scripts() {
        let image = json!({"type": "image", "mimeType": "image/png", "data": "AA=="});
        let mut result = json!({
            "content": [{"type": "text", "text": "x"}, image],
            "structuredContent": {"ok": true},
        });
        show_image(&mut result);
        assert_eq!(
            result["structuredContent"],
            json!({"ok": true, "image": image})
        );
        let mut failed = json!({"content": [image], "structuredContent": {"ok": false}});
        show_image(&mut failed);
        assert_eq!(failed["structuredContent"], json!({"ok": false}));
    }

    #[test]
    fn a_screenshot_describes_its_image_to_scripts() {
        let outcome = |ok: bool| json!({"properties": {"ok": {"const": ok}}, "required": ["ok"]});
        let mut schema = json!({"oneOf": [outcome(true), outcome(false)]});
        describe_image(&mut schema);
        assert_eq!(schema["oneOf"][0]["required"], json!(["ok", "image"]));
        assert!(schema["oneOf"][0]["properties"]["image"].is_object());
        assert_eq!(schema["oneOf"][1], outcome(false));
        describe_image(&mut json!({}));
    }
}
