//! 精简 stdio MCP 服务器（仅提供防睡眠租约/心跳/释放/状态，不含任何额度仪表盘或费用统计工具）。
//! 改编自 Barista (`rust/barista/src/mcp.rs`, Copyright (c) 2026 Connor Bescos, MIT License)。

use crate::ipc::ControlClient;
use crate::models::*;
use serde_json::{json, Map, Value};
use std::io::{BufRead, Write};

const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub struct McpServer {
    pub pipe_path: String,
}

impl McpServer {
    pub fn run(&self) {
        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        let mut initialized = false;
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            while matches!(line.last(), Some(b'\n' | b'\r')) {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            let mut id = Value::Null;
            match self.handle_line(&line, &mut initialized, &mut id) {
                Ok(Some(res)) => emit(json!({"jsonrpc": "2.0", "id": id, "result": res})),
                Ok(None) => {}
                Err((code, msg)) => emit(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": code, "message": msg}
                })),
            }
        }
    }

    fn handle_line(
        &self,
        line: &[u8],
        initialized: &mut bool,
        response_id: &mut Value,
    ) -> std::result::Result<Option<Value>, (i64, String)> {
        let decoded: Value =
            serde_json::from_slice(line).map_err(|_| (-32700, "Invalid JSON".to_string()))?;
        let Value::Object(req) = decoded else {
            return Err((-32600, "Expected JSON-RPC object".to_string()));
        };
        if let Some(id) = req.get("id") {
            *response_id = id.clone();
        }
        let method = req
            .get("method")
            .and_then(Value::as_str)
            .ok_or((-32600, "Missing method".to_string()))?;
        if !req.contains_key("id") {
            return Ok(None);
        }
        let params = req
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let result = match method {
            "initialize" => {
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(PROTOCOL_VERSIONS[0]);
                *initialized = true;
                json!({
                    "protocolVersion": if PROTOCOL_VERSIONS.contains(&requested) { requested } else { PROTOCOL_VERSIONS[0] },
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "agent-awake", "title": "Agent Awake", "version": VERSION},
                    "instructions": "Acquire a wake lease only during active long-running work, heartbeat periodically, and release immediately when finished or waiting on the user."
                })
            }
            "ping" => json!({}),
            "tools/list" => {
                if !*initialized {
                    return Err((-32000, "Not initialized".to_string()));
                }
                json!({"tools": tool_definitions()})
            }
            "tools/call" => {
                if !*initialized {
                    return Err((-32000, "Not initialized".to_string()));
                }
                self.call_tool(&params)?
            }
            _ => return Err((-32601, format!("Unsupported method: {method}"))),
        };
        Ok(Some(result))
    }

    fn call_tool(&self, params: &Map<String, Value>) -> std::result::Result<Value, (i64, String)> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params
            .get("arguments")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let req = match name {
            "agent_awake_status" => ControlRequest::simple(ControlAction::Status),
            "agent_awake_acquire" => ControlRequest {
                title: Some(
                    args.get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("Antigravity MCP 任务")
                        .to_string(),
                ),
                seconds: Some(
                    args.get("ttl_seconds")
                        .and_then(Value::as_f64)
                        .unwrap_or(300.0),
                ),
                process_id: args.get("pid").and_then(Value::as_i64).map(|v| v as i32),
                ..ControlRequest::simple(ControlAction::McpAcquire)
            },
            "agent_awake_heartbeat" => ControlRequest {
                id: args.get("id").and_then(Value::as_str).map(String::from),
                seconds: Some(
                    args.get("ttl_seconds")
                        .and_then(Value::as_f64)
                        .unwrap_or(300.0),
                ),
                detail: args
                    .get("message")
                    .and_then(Value::as_str)
                    .map(String::from),
                ..ControlRequest::simple(ControlAction::McpHeartbeat)
            },
            "agent_awake_release" => ControlRequest {
                id: args.get("id").and_then(Value::as_str).map(String::from),
                ..ControlRequest::simple(ControlAction::McpRelease)
            },
            _ => return Err((-32602, format!("Unknown tool: {name}"))),
        };

        let client = ControlClient::new(&self.pipe_path);
        match client.send(&req) {
            Ok(reply) => {
                let text = serde_json::to_string(&reply).unwrap_or_default();
                Ok(json!({
                    "content": [{"type": "text", "text": text}],
                    "isError": !reply.ok
                }))
            }
            Err(err) => Ok(json!({
                "content": [{"type": "text", "text": err.to_string()}],
                "isError": true
            })),
        }
    }
}

fn emit(val: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(&val).unwrap_or_default());
    let _ = out.flush();
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "agent_awake_status",
            "description": "Query current sleep-prevention status and active tasks.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "agent_awake_acquire",
            "description": "Acquire an expiring sleep-prevention lease for an active task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": {"type": "string"},
                    "ttl_seconds": {"type": "number", "default": 300},
                    "pid": {"type": "integer"}
                },
                "required": ["title"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "agent_awake_heartbeat",
            "description": "Renew an active MCP wake lease.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "ttl_seconds": {"type": "number", "default": 300},
                    "message": {"type": "string"}
                },
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "agent_awake_release",
            "description": "Release your active MCP wake lease.",
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "string"}},
                "required": ["id"],
                "additionalProperties": false
            }
        }),
    ]
}
