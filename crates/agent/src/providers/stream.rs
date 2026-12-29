//! What a running turn adds to the timeline. Consumers join consecutive replies and thoughts,
//! so each event carries only its new text.

use std::collections::{BTreeMap, HashMap, HashSet};

use paseo_protocol::{AgentTimelineItem, McpToolIdentity, ToolCallDetail, ToolCallStatus};
use serde_json::{Value, json};

use super::common::{
    assistant_message, map_tool_detail, new_id, reasoning_item, tool_call_item, with_mcp,
};
use super::omp::subagents::task_detail;
use super::pi::mcp_tools;

use crate::ProviderImageStore;
use crate::provider_image::Image;

pub(crate) fn assistant_chunk(text: String, message_id: Option<String>) -> AgentTimelineItem {
    AgentTimelineItem::AssistantMessage { text, message_id }
}

/// The text already sent for each item of a provider that also reports items in full.
#[derive(Default)]
pub(crate) struct StreamedText(HashMap<String, String>);

impl StreamedText {
    pub(crate) fn push(&mut self, id: &str, delta: &str) {
        self.0.entry(id.to_owned()).or_default().push_str(delta);
    }

    pub(crate) fn sent(&self, id: &str) -> &str {
        self.0.get(id).map_or("", String::as_str)
    }

    pub(crate) fn remove(&mut self, id: &str) {
        self.0.remove(id);
    }

    /// What `full` adds to the text sent for the item, or `None` when it does not continue it.
    pub(crate) fn advance(&mut self, id: &str, full: &str) -> Option<String> {
        let added = full.strip_prefix(self.sent(id))?.to_owned();
        self.push(id, &added);
        Some(added)
    }
}

/// Copies the fields an update carries over the snapshot of its item.
pub(crate) fn merge_update(snapshot: &mut Value, update: &Value) {
    if let (Some(snapshot), Some(update)) = (snapshot.as_object_mut(), update.as_object()) {
        for (key, value) in update.iter().filter(|(_, value)| !value.is_null()) {
            snapshot.insert(key.clone(), value.clone());
        }
    }
}

/// The text a Pi or OMP tool returned, given the content of its result.
pub(crate) fn tool_result_text(content: &[Value]) -> String {
    let texts: Vec<&str> = content
        .iter()
        .filter_map(|block| match block["type"].as_str()? {
            "text" => block["text"].as_str(),
            "image" => Some("[image]"),
            _ => None,
        })
        .collect();
    texts.join("\n")
}

/// The text of a message, without its images.
pub(crate) fn content_text(content: &Value, separator: &str) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

/// Adds the purpose that OMP reports beside the arguments of a call (upstream `withOmpToolIntent`).
/// An argument named `i` belongs to the tool.
pub(crate) fn with_intent(mut item: AgentTimelineItem, intent: Option<&str>) -> AgentTimelineItem {
    if let (AgentTimelineItem::ToolCall { metadata, .. }, Some(intent)) = (&mut item, intent) {
        let metadata = metadata.get_or_insert_default();
        metadata.insert("intent".to_owned(), json!(intent));
    }
    item
}

/// The row of a message that Pi, OMP or one of their extensions added.
pub(crate) fn custom_message(message: &Value, text: String, call_id: String) -> AgentTimelineItem {
    let name = message["customType"].as_str().map(str::trim);
    let name = name.filter(|name| !name.is_empty());
    let name = name.unwrap_or("custom-message").to_owned();
    let detail = ToolCallDetail::PlainText {
        label: None,
        text: Some(text),
        icon: None,
    };
    tool_call_item(call_id, name, ToolCallStatus::Completed, detail, None)
}

#[derive(Default)]
struct ContentBlock {
    chunks: Vec<(bool, String)>,
    complete: bool,
}

/// The replies and tool calls of a Pi or OMP session.
///
/// Pi and OMP number the blocks of a message and can still extend an earlier block after a later
/// one started. The timeline only grows at its end, so later blocks wait for the earlier ones
/// (upstream `MessageContentStream`).
#[derive(Default)]
pub(crate) struct ReplyStream {
    message_id: Option<String>,
    blocks: BTreeMap<u64, ContentBlock>,
    completed: HashSet<u64>,
    /// Only the start of a call carries its arguments.
    calls: HashMap<String, Value>,
    /// The purposes that OMP gives beside the arguments.
    intents: HashMap<String, String>,
    /// The MCP tools behind the names of tools that Paseo runs for the session.
    bridged: HashMap<String, McpToolIdentity>,
    /// The MCP servers that Pi connects to itself.
    servers: Vec<String>,
    /// OMP's own tools have rows of their own.
    omp: bool,
    /// Where the images that tools return go.
    pub(crate) images: Option<ProviderImageStore>,
}

impl ReplyStream {
    /// The server and tool behind a name OMP uses.
    pub(crate) fn bridged(&self, name: &str) -> Option<&McpToolIdentity> {
        self.bridged.get(name)
    }

    /// Pi with Paseo's own tools, which keep their plain names.
    pub(crate) fn pi(bridged: HashMap<String, McpToolIdentity>, servers: Vec<String>) -> Self {
        Self {
            bridged,
            servers,
            ..Self::default()
        }
    }

    pub(crate) fn omp(bridged: HashMap<String, McpToolIdentity>) -> Self {
        Self {
            bridged,
            omp: true,
            ..Self::default()
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self {
            bridged: std::mem::take(&mut self.bridged),
            servers: std::mem::take(&mut self.servers),
            omp: self.omp,
            images: self.images.take(),
            ..Self::default()
        };
    }

    /// The timeline items `event` adds.
    pub(crate) fn items(&mut self, event: &Value) -> Vec<AgentTimelineItem> {
        let message = &event["message"];
        let response_id = || message["responseId"].as_str().map(str::to_owned);
        match event["type"].as_str().unwrap_or_default() {
            "message_start" if message["role"] == "assistant" => {
                let items = self.finish_message(None);
                self.message_id = response_id();
                items
            }
            "message_update" => {
                if message["role"]
                    .as_str()
                    .is_some_and(|role| role != "assistant")
                {
                    return Vec::new();
                }
                // OMP names the message on the update itself.
                let named = event["messageId"].as_str().map(str::to_owned);
                let chunks = self.update(&event["assistantMessageEvent"]);
                self.show(chunks, named.or_else(response_id))
            }
            "message_end" if message["role"] == "assistant" => {
                let items = self.finish_message(response_id());
                self.message_id = None;
                items
            }
            "agent_end" | "agent_settled" => self.finish_message(None),
            "tool_execution_start" | "tool_execution_update" => vec![self.tool_call(event)],
            "tool_execution_end" => {
                let blocks = event["result"]["content"].as_array();
                let images = blocks
                    .into_iter()
                    .flatten()
                    .filter_map(|block| Image::from_block(block)?.markdown(self.images.as_ref()))
                    .map(assistant_message)
                    .collect::<Vec<_>>();
                let mut items = vec![self.tool_call(event)];
                items.extend(images);
                items
            }
            _ => Vec::new(),
        }
    }

    fn finish_message(&mut self, response_id: Option<String>) -> Vec<AgentTimelineItem> {
        for block in self.blocks.values_mut() {
            block.complete = true;
        }
        let chunks = self.ready();
        self.completed.clear();
        self.show(chunks, response_id)
    }

    /// The `(is thought, text)` chunks that can be shown now.
    fn update(&mut self, event: &Value) -> Vec<(bool, String)> {
        let index = event["contentIndex"].as_u64();
        let kind = event["type"].as_str().unwrap_or_default();
        if let "text_delta" | "thinking_delta" = kind {
            let text = event["delta"].as_str().unwrap_or_default().to_owned();
            let chunk = (kind == "thinking_delta", text);
            let Some(index) = index.filter(|index| !self.completed.contains(index)) else {
                return vec![chunk];
            };
            self.blocks.entry(index).or_default().chunks.push(chunk);
            return self.ready();
        }
        let Some(index) = index else {
            return Vec::new();
        };
        match kind {
            "text_start" | "thinking_start" if !self.completed.contains(&index) => {
                self.blocks.entry(index).or_default();
            }
            "text_end" | "thinking_end" => match self.blocks.get_mut(&index) {
                Some(block) => block.complete = true,
                None => {
                    self.completed.insert(index);
                }
            },
            _ => {}
        }
        self.ready()
    }

    fn ready(&mut self) -> Vec<(bool, String)> {
        let mut chunks = Vec::new();
        while let Some(mut block) = self.blocks.first_entry() {
            chunks.append(&mut block.get_mut().chunks);
            if !block.get().complete {
                break;
            }
            self.completed.insert(*block.key());
            block.remove();
        }
        chunks
    }

    fn show(
        &mut self,
        chunks: Vec<(bool, String)>,
        response_id: Option<String>,
    ) -> Vec<AgentTimelineItem> {
        chunks
            .into_iter()
            .filter(|(_, text)| !text.is_empty())
            .map(|(thought, text)| {
                if thought {
                    return reasoning_item(text);
                }
                let id = self
                    .message_id
                    .get_or_insert_with(|| response_id.clone().unwrap_or_else(new_id));
                assistant_chunk(text, Some(id.clone()))
            })
            .collect()
    }

    fn tool_call(&mut self, event: &Value) -> AgentTimelineItem {
        let id = event["toolCallId"].as_str().unwrap_or("tool");
        if let Some(intent) = event["intent"].as_str().filter(|_| self.omp) {
            self.intents.insert(id.to_owned(), intent.to_owned());
        }
        let intent = if event["type"] == "tool_execution_end" {
            self.intents.remove(id)
        } else {
            self.intents.get(id).cloned()
        };
        with_intent(self.tool_row(event), intent.as_deref())
    }

    fn tool_row(&mut self, event: &Value) -> AgentTimelineItem {
        let call_id = event["toolCallId"].as_str().unwrap_or("tool").to_owned();
        let name = event["toolName"].as_str().unwrap_or("tool").to_owned();
        if let Some(args) = event.get("args").filter(|args| !args.is_null()) {
            self.calls.insert(call_id.clone(), args.clone());
        }
        let ended = event["type"] == "tool_execution_end";
        let args = if ended {
            self.calls.remove(&call_id)
        } else {
            self.calls.get(&call_id).cloned()
        };
        let args = args.unwrap_or_else(|| json!({}));
        let status = match ended {
            true if event["isError"] == true => ToolCallStatus::Failed,
            true => ToolCallStatus::Completed,
            false => ToolCallStatus::Running,
        };
        let result = event.get("result").or_else(|| event.get("partialResult"));
        let output = result
            .and_then(|result| match result {
                Value::String(text) => Some(text.clone()),
                Value::Null => None,
                result => Some(match result["content"].as_array() {
                    Some(content) => tool_result_text(content),
                    None => result.to_string(),
                }),
            })
            .filter(|output| !output.is_empty());
        let error = output.clone().filter(|_| status == ToolCallStatus::Failed);
        let details = result.map_or(&Value::Null, |result| &result["details"]);
        // The result of a Pi tool can name another server than the one its name suggests.
        let elsewhere = !self.omp
            && details["server"].is_string()
            && (details["server"] != "paseo" || details["tool"] != name);
        if let Some(tool) = self.bridged.get(&name).filter(|_| !elsewhere) {
            let detail = ToolCallDetail::Unknown {
                input: args,
                output: result.cloned().unwrap_or(Value::Null),
            };
            let name = if self.omp {
                format!("{} / {}", tool.server, tool.tool)
            } else {
                name
            };
            let item = tool_call_item(call_id, name, status, detail, error);
            return with_mcp(item, Some(tool.clone()));
        }
        let detail = if self.omp && name == "task" {
            task_detail(&args, output.as_deref(), details)
        } else {
            map_tool_detail(&name, &args, output.as_deref())
        };
        let (name, mcp) = if self.omp {
            (name, None)
        } else {
            mcp_tools::identify(name, &args, details, &self.servers)
        };
        with_mcp(tool_call_item(call_id, name, status, detail, error), mcp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_text_adds_only_what_was_not_sent() {
        let mut texts = StreamedText::default();
        texts.push("a", "Hel");
        assert_eq!(texts.advance("a", "Hello").as_deref(), Some("lo"));
        assert_eq!(texts.advance("a", "Hello").as_deref(), Some(""));
        assert_eq!(texts.advance("a", "Bye"), None);
        assert_eq!(texts.advance("b", "Bye").as_deref(), Some("Bye"));
    }

    #[test]
    fn replies_stream_in_block_order_with_one_id_per_message() {
        let mut replies = ReplyStream::default();
        let mut shown = Vec::new();
        for event in [
            json!({"type": "message_start", "message": {"role": "assistant", "responseId": "r1"}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "thinking_start", "contentIndex": 0}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 1, "delta": "Hel"}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "thinking_delta", "contentIndex": 0, "delta": "Hm"}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "thinking_end", "contentIndex": 0}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 1, "delta": "lo"}}),
            json!({"type": "message_end", "message": {"role": "assistant"}}),
            json!({"type": "message_start", "message": {"role": "assistant"}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "Bye"}}),
            json!({"type": "message_start", "message": {"role": "assistant"}}),
            json!({"type": "message_update", "message": {"role": "assistant", "responseId": "r3"},
                "assistantMessageEvent": {"type": "text_delta", "delta": "Late"}}),
        ] {
            shown.extend(replies.items(&event));
        }
        let late = assistant_chunk("Late".into(), Some("r3".into()));
        assert_eq!(shown.pop(), Some(late));
        let Some(AgentTimelineItem::AssistantMessage {
            text,
            message_id: Some(last),
        }) = shown.pop()
        else {
            panic!("{shown:?}");
        };
        assert_eq!(text, "Bye");
        assert_ne!(last, "r1");
        assert_eq!(
            shown,
            [
                reasoning_item("Hm".into()),
                assistant_chunk("Hel".into(), Some("r1".into())),
                assistant_chunk("lo".into(), Some("r1".into())),
            ]
        );
    }

    #[test]
    fn omp_calls_keep_the_purpose_reported_beside_their_arguments() {
        let start = json!({"type": "tool_execution_start", "toolCallId": "c", "toolName": "bash",
            "args": {"command": "ls", "i": "own"}, "intent": "List files"});
        let update = json!({"type": "tool_execution_update", "toolCallId": "c", "toolName": "bash",
            "partialResult": "a"});
        let end = json!({"type": "tool_execution_end", "toolCallId": "c", "toolName": "bash",
            "result": "a"});
        let mut plain = start.clone();
        plain.as_object_mut().unwrap().remove("intent");
        let mut replies = ReplyStream::omp(HashMap::new());
        let mut metadata = |event: &Value| json!(replies.items(event)[0])["metadata"].take();
        for event in [&start, &update, &end] {
            assert_eq!(metadata(event), json!({"intent": "List files"}));
        }
        assert_eq!(metadata(&plain), Value::Null);
        let pi = ReplyStream::default().items(&start);
        assert_eq!(json!(pi[0])["metadata"], Value::Null);
    }

    #[test]
    fn pi_calls_name_the_mcp_tool_that_ran() {
        let own = McpToolIdentity {
            server: "paseo".into(),
            tool: "list_agents".into(),
        };
        let bridged = HashMap::from([("list_agents".to_owned(), own)]);
        let mut replies = ReplyStream::pi(bridged, vec!["files".into()]);
        replies.reset();
        let mut shown = |event: Value| {
            let row = json!(replies.items(&event)[0]);
            json!([row["name"], row["mcp"]])
        };
        let files = json!({"server": "files", "tool": "read"});
        let start = json!({"type": "tool_execution_start", "toolCallId": "c", "toolName": "mcp",
            "args": {"tool": "files_read"}});
        assert_eq!(shown(start), json!(["files.read", files]));
        let other = json!({"server": "other", "tool": "x"});
        let end = |name: &str| {
            json!({"type": "tool_execution_end", "toolCallId": "c", "toolName": name,
                "result": {"content": [], "details": other}})
        };
        assert_eq!(shown(end("mcp")), json!(["other.x", other]));
        let start = |name: &str| json!({"type": "tool_execution_start", "toolCallId": "d", "toolName": name});
        assert_eq!(
            shown(start("list_agents")),
            json!(["list_agents", {"server": "paseo", "tool": "list_agents"}])
        );
        assert_eq!(shown(end("list_agents")), json!(["list_agents", null]));
    }

    #[test]
    fn an_ended_call_keeps_its_arguments_and_shows_the_result_as_text() {
        let mut replies = ReplyStream::default();
        replies.items(&json!({"type": "tool_execution_start", "toolCallId": "c", "toolName": "bash", "args": {"command": "ls"}}));
        let items = replies.items(&json!({"type": "tool_execution_end", "toolCallId": "c", "toolName": "bash",
            "result": {"content": [{"type": "text", "text": "a.txt"}], "details": {}}, "isError": false}));
        let [AgentTimelineItem::ToolCall { detail, status, .. }] = items.as_slice() else {
            panic!("{items:?}");
        };
        assert_eq!(*status, ToolCallStatus::Completed);
        let ToolCallDetail::Shell {
            command, output, ..
        } = detail
        else {
            panic!("{detail:?}");
        };
        assert_eq!((command.as_str(), output.as_deref()), ("ls", Some("a.txt")));
    }
}
