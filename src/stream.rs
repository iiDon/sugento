//! Reads Claude Code's `stream-json` output: one line in, zero or more chat
//! rows out. Lines of a kind we do not know, and broken lines, give nothing.
//!
//! A row follows the chat design notes (issue #70): an id, a role, blocks and
//! a state. A row with the id of an earlier one is about the same thing: the
//! result of a tool call arrives under the id of the call.

use serde_json::Value;

/// A result preview is cut at this many characters.
const PREVIEW: usize = 80;

/// The id of the one temporary row for words still being written.
const STREAMING: &str = "streaming";

#[derive(Clone, Debug, PartialEq)]
pub enum Role {
    Assistant,
    Tool,
    /// The app's side of things: here, why a turn failed.
    System,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Text(String),
    ToolCall {
        name: String,
        input: Value,
    },
    /// The first line of what the tool gave back, cut short.
    ToolResult(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub role: Role,
    pub blocks: Vec<Block>,
    pub state: State,
}

impl Row {
    fn new(id: impl Into<String>, role: Role, block: Block, state: State) -> Self {
        Self {
            id: id.into(),
            role,
            blocks: vec![block],
            state,
        }
    }

    /// The words of a message row.
    pub fn text(&self) -> Option<&str> {
        self.blocks.iter().find_map(|block| match block {
            Block::Text(text) => Some(text.as_str()),
            _ => None,
        })
    }

    /// The name and input, when this row starts a tool call.
    pub fn call(&self) -> Option<(&str, &Value)> {
        self.blocks.iter().find_map(|block| match block {
            Block::ToolCall { name, input } => Some((name.as_str(), input)),
            _ => None,
        })
    }

    /// The preview of what a tool gave back; `None` while it runs.
    pub fn result(&self) -> Option<&str> {
        self.blocks.iter().find_map(|block| match block {
            Block::ToolResult(preview) => Some(preview.as_str()),
            _ => None,
        })
    }
}

/// Keeps the list of tool rows of a turn: a call adds a row, its result
/// completes that row. A result with no call is dropped.
pub fn add(rows: &mut Vec<Row>, row: Row) {
    if row.call().is_some() {
        rows.push(row);
    } else if let Some(old) = rows.iter_mut().rev().find(|old| old.id == row.id) {
        old.state = row.state;
        old.blocks.extend(row.blocks);
    }
}

/// The rows in one line of output.
pub fn parse(line: &str) -> Vec<Row> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    match value["type"].as_str().unwrap_or_default() {
        "assistant" => message(&value),
        "user" => results(&value),
        // Words arriving while the message is still being written.
        "stream_event" => {
            let event = &value["event"];
            match event["delta"]["text"].as_str() {
                Some(piece) if event["type"].as_str() == Some("content_block_delta") => {
                    let block = Block::Text(piece.to_owned());
                    vec![Row::new(STREAMING, Role::Assistant, block, State::Running)]
                }
                _ => Vec::new(),
            }
        }
        "result" if value["is_error"].as_bool().unwrap_or(false) => {
            let text = value["result"].as_str().unwrap_or("The turn failed.");
            let block = Block::Text(text.to_owned());
            vec![Row::new("error", Role::System, block, State::Failed)]
        }
        _ => Vec::new(),
    }
}

/// A finished piece of the agent's message: text, or a tool call.
fn message(value: &Value) -> Vec<Row> {
    let Some(parts) = value["message"]["content"].as_array() else {
        return Vec::new();
    };
    let line_id = value["uuid"].as_str().unwrap_or_default();
    let rows = parts.iter().enumerate().filter_map(|(index, part)| {
        match part["type"].as_str().unwrap_or_default() {
            "text" => {
                let block = Block::Text(part["text"].as_str()?.to_owned());
                let id = format!("{line_id}-{index}");
                Some(Row::new(id, Role::Assistant, block, State::Done))
            }
            "tool_use" => {
                let id = part["id"].as_str().unwrap_or_default();
                let block = Block::ToolCall {
                    name: part["name"].as_str().unwrap_or("tool").to_owned(),
                    input: part["input"].clone(),
                };
                Some(Row::new(id, Role::Tool, block, State::Running))
            }
            _ => None,
        }
    });
    rows.collect()
}

/// What tools gave back, which the CLI writes as a "user" message.
fn results(value: &Value) -> Vec<Row> {
    let Some(parts) = value["message"]["content"].as_array() else {
        return Vec::new();
    };
    parts
        .iter()
        .filter(|part| part["type"].as_str() == Some("tool_result"))
        .filter_map(|part| {
            let id = part["tool_use_id"].as_str()?;
            let state = if part["is_error"].as_bool().unwrap_or(false) {
                State::Failed
            } else {
                State::Done
            };
            let block = Block::ToolResult(preview(&part["content"]));
            Some(Row::new(id, Role::Tool, block, state))
        })
        .collect()
}

/// The first line with something on it. The content is a text, or a list of
/// parts of which some are text.
fn preview(content: &Value) -> String {
    let text = content.as_str().or_else(|| {
        content
            .as_array()?
            .iter()
            .find_map(|part| part["text"].as_str())
    });
    let line = text
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .replace('\t', " ");
    if line.chars().count() <= PREVIEW {
        line
    } else {
        let cut: String = line.chars().take(PREVIEW).collect();
        format!("{cut}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Lines as Claude Code 2.1.341 writes them, with the fields we do not
    // read cut out.
    const TEXT: &str = r#"{"type":"assistant","message":{"model":"claude-haiku-5-5","id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}]},"parent_tool_use_id":null,"session_id":"s1","uuid":"u1"}"#;
    const CALL: &str = r#"{"type":"assistant","message":{"id":"msg_1","role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"C:\\w\\a.txt"},"caller":{"type":"direct"}}]},"parent_tool_use_id":null,"session_id":"s1","uuid":"u2"}"#;
    const RESULT: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_1","type":"tool_result","content":"1\talpha\n2\t"}]},"parent_tool_use_id":null,"session_id":"s1","uuid":"u3"}"#;
    const FAILED: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"File does not exist.","is_error":true,"tool_use_id":"toolu_1"}]},"session_id":"s1","uuid":"u4"}"#;
    const DELTA: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"The fi"}},"session_id":"s1","uuid":"u5"}"#;
    const ERROR: &str = r#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your limit · resets 3pm (Europe/London)","session_id":"s1"}"#;

    #[test]
    fn text_is_a_finished_row_and_a_delta_a_running_one() {
        let rows = parse(TEXT);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, Role::Assistant);
        assert_eq!(rows[0].state, State::Done);
        assert_eq!(rows[0].text(), Some("ok"));

        let rows = parse(DELTA);
        assert_eq!(rows[0].id, STREAMING);
        assert_eq!(rows[0].state, State::Running);
        assert_eq!(rows[0].text(), Some("The fi"));
    }

    #[test]
    fn a_result_completes_the_row_of_its_call() {
        let mut rows = Vec::new();
        parse(CALL).into_iter().for_each(|row| add(&mut rows, row));
        assert_eq!(rows[0].state, State::Running);
        assert_eq!(rows[0].call().unwrap().0, "Read");
        assert_eq!(rows[0].result(), None);

        parse(RESULT)
            .into_iter()
            .for_each(|row| add(&mut rows, row));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, State::Done);
        assert_eq!(rows[0].result(), Some("1 alpha"));
    }

    #[test]
    fn a_failed_tool_and_a_failed_turn_are_failed_rows() {
        let rows = parse(FAILED);
        assert_eq!(rows[0].state, State::Failed);
        assert_eq!(rows[0].result(), Some("File does not exist."));

        let rows = parse(ERROR);
        assert_eq!(rows[0].role, Role::System);
        assert_eq!(rows[0].state, State::Failed);
        assert!(rows[0].text().unwrap().contains("hit your limit"));
    }

    #[test]
    fn a_long_result_given_as_parts_is_cut() {
        let long = "é".repeat(200);
        let line = serde_json::json!({"type": "user", "message": {"content": [{
            "type": "tool_result",
            "tool_use_id": "toolu_1",
            "content": [{"type": "text", "text": format!("\n  {long}\nmore")}],
        }]}});
        let rows = parse(&line.to_string());
        assert_eq!(rows[0].result().unwrap().chars().count(), PREVIEW + 1);
    }

    #[test]
    fn a_result_of_exactly_the_preview_length_is_not_cut() {
        // Exactly PREVIEW characters: unchanged, no ellipsis.
        let exact = "é".repeat(PREVIEW);
        assert_eq!(preview(&serde_json::json!(exact)), exact);

        // One over: cut to PREVIEW characters, then an ellipsis.
        let over = "é".repeat(PREVIEW + 1);
        let expected = format!("{exact}…");
        assert_eq!(preview(&serde_json::json!(over)), expected);

        // Whitespace only: nothing left to show.
        assert_eq!(preview(&serde_json::json!("  \n\t \n")), "");
    }

    #[test]
    fn unknown_and_broken_lines_give_nothing() {
        for line in [
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#,
            r#"{"type":"system","subtype":"thinking_tokens","session_id":"s1"}"#,
            r#"{"type":"something_new","message":{"content":[{"type":"text","text":"x"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":""}]}}"#,
            r#"{"type":"user","message":{"content":"a plain message"}}"#,
            r#"{"type":"result","is_error":false,"result":"done"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"te"#,
            "not json",
            "",
        ] {
            assert!(parse(line).is_empty(), "{line}");
        }
        // A result whose call was never seen changes nothing.
        let mut rows = Vec::new();
        parse(RESULT)
            .into_iter()
            .for_each(|row| add(&mut rows, row));
        assert!(rows.is_empty());
    }
}
