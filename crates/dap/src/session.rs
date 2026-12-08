//! High-level DAP `DebugSession` controller and inline debug value extractor.

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::adapters::PathMapper;
use crate::breakpoints::SourceBreakpoint;
use crate::protocol::{DapEvent, DapMessage, DapResponse, DapTransport};
use crate::DapError;

/// Subset of adapter capabilities returned by `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    #[serde(default, rename = "supportsConfigurationDoneRequest")]
    pub supports_configuration_done_request: bool,
    #[serde(default, rename = "supportsConditionalBreakpoints")]
    pub supports_conditional_breakpoints: bool,
    #[serde(default, rename = "supportsHitConditionalBreakpoints")]
    pub supports_hit_conditional_breakpoints: bool,
    #[serde(default, rename = "supportsLogPoints")]
    pub supports_log_points: bool,
    #[serde(default, rename = "supportsReadMemoryRequest")]
    pub supports_read_memory_request: bool,
    #[serde(default, rename = "supportsDisassembleRequest")]
    pub supports_disassemble_request: bool,
    #[serde(default, rename = "supportsEvaluateForHovers")]
    pub supports_evaluate_for_hovers: bool,
    #[serde(skip)]
    pub raw: Value,
}

/// Source descriptor inside DAP stack frames and breakpoint responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DapSource {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default, rename = "sourceReference")]
    pub source_reference: Option<i64>,
}

/// A thread or goroutine reported by DAP `threads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadInfo {
    pub id: i64,
    pub name: String,
}

/// A single frame in a call stack returned by DAP `stackTrace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackFrame {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub source: Option<DapSource>,
    pub line: u32,
    #[serde(default)]
    pub column: u32,
    #[serde(default, rename = "instructionPointerReference")]
    pub instruction_pointer_reference: Option<String>,
}

/// Variable scope returned by DAP `scopes` (e.g. Locals, Arguments, Globals).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub name: String,
    #[serde(rename = "variablesReference")]
    pub variables_reference: i64,
    #[serde(default)]
    pub expensive: bool,
    #[serde(default, rename = "namedVariables")]
    pub named_variables: Option<i64>,
    #[serde(default, rename = "indexedVariables")]
    pub indexed_variables: Option<i64>,
}

/// Variable entry returned by DAP `variables`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variable {
    pub name: String,
    pub value: String,
    #[serde(default, rename = "type")]
    pub var_type: Option<String>,
    #[serde(default, rename = "variablesReference")]
    pub variables_reference: i64,
    #[serde(default, rename = "evaluateName")]
    pub evaluate_name: Option<String>,
}

/// Expression evaluation result (for Watch panel, Evaluate console, or hovers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluateResult {
    pub result: String,
    #[serde(default, rename = "type")]
    pub var_type: Option<String>,
    #[serde(default, rename = "variablesReference")]
    pub variables_reference: i64,
}

/// Raw memory block returned by DAP `readMemory` (base64-encoded bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryData {
    pub address: String,
    #[serde(default, rename = "unreadableBytes")]
    pub unreadable_bytes: Option<u64>,
    #[serde(default, rename = "data")]
    pub data_base64: Option<String>,
}

/// Disassembled instruction returned by DAP `disassemble`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisassembledInstruction {
    pub address: String,
    #[serde(default, rename = "instructionBytes")]
    pub instruction_bytes: Option<String>,
    pub instruction: String,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub line: Option<u32>,
}

/// Breakpoint verification result returned by DAP `setBreakpoints`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedBreakpoint {
    #[serde(default)]
    pub id: Option<i64>,
    pub verified: bool,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub message: Option<String>,
}

/// Structured payload of a DAP `stopped` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedEvent {
    pub reason: String,
    #[serde(default, rename = "threadId")]
    pub thread_id: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "allThreadsStopped")]
    pub all_threads_stopped: Option<bool>,
    #[serde(default)]
    pub text: Option<String>,
}

/// Structured payload of a DAP `output` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputEvent {
    #[serde(default)]
    pub category: Option<String>,
    pub output: String,
}

/// Variable value projected inline onto a 1-based source line in the editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineDebugValue {
    pub line: u32,
    pub name: String,
    pub value: String,
    pub var_type: Option<String>,
}

/// Maps active stack-frame variables onto 1-based editor source lines up to `stop_line`.
///
/// Scans `context_lines_above` lines ending at `stop_line` (inclusive), matching variable
/// identifiers on whole-identifier boundaries (including PHP `$var` prefixes) while skipping
/// line comments. Each variable is anchored to the latest matching line at or above `stop_line`
/// so values appear directly beside their most recent reference in the stopped frame.
pub fn extract_inline_debug_values(
    source_text: &str,
    stop_line: u32,
    variables: &[Variable],
    context_lines_above: u32,
) -> Vec<InlineDebugValue> {
    if stop_line == 0 || variables.is_empty() {
        return Vec::new();
    }

    let lines: Vec<&str> = source_text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    let max_line = (stop_line as usize).min(lines.len());
    let window = context_lines_above.max(1) as usize;
    let min_line = max_line.saturating_sub(window).max(1);

    let mut results = Vec::new();
    let mut seen_pair: BTreeSet<(u32, String)> = BTreeSet::new();

    for var in variables {
        let ident = var.name.trim();
        if ident.is_empty() {
            continue;
        }
        // Scan backwards from stop_line to anchor inline display at the most recent reference.
        for line_no in (min_line..=max_line).rev() {
            let raw_line = lines[line_no - 1];
            let code_part = strip_line_comment(raw_line);
            if contains_identifier(code_part, ident) {
                let key = (line_no as u32, ident.to_string());
                if seen_pair.insert(key) {
                    results.push(InlineDebugValue {
                        line: line_no as u32,
                        name: var.name.clone(),
                        value: var.value.clone(),
                        var_type: var.var_type.clone(),
                    });
                }
                break;
            }
        }
    }

    results.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.name.cmp(&b.name)));
    results
}

fn strip_line_comment(line: &str) -> &str {
    // Strip // or # comments outside of basic double/single quotes.
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && (in_single || in_double) {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double {
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                return &line[..i];
            }
            if b == b'#' {
                return &line[..i];
            }
        }
        i += 1;
    }
    line
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn contains_identifier(line: &str, ident: &str) -> bool {
    let haystack = line.as_bytes();
    let needle = ident.as_bytes();
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }

    let mut pos = 0;
    while let Some(offset) = line[pos..].find(ident) {
        let start = pos + offset;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_ident_char(haystack[start - 1]);
        let right_ok = end == haystack.len() || !is_ident_char(haystack[end]);
        if left_ok && right_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

/// Stateful DAP client managing sequence numbers, request/response matching, and event queuing.
pub struct DebugSession {
    transport: DapTransport,
    adapter_id: String,
    path_mapper: PathMapper,
    next_seq: i64,
    capabilities: Option<Capabilities>,
    pending_events: VecDeque<DapEvent>,
}

impl DebugSession {
    /// Creates a new debug session over an established `DapTransport`.
    pub fn new(
        transport: DapTransport,
        adapter_id: impl Into<String>,
        path_mapper: PathMapper,
    ) -> Self {
        Self {
            transport,
            adapter_id: adapter_id.into(),
            path_mapper,
            next_seq: 1,
            capabilities: None,
            pending_events: VecDeque::new(),
        }
    }

    pub fn capabilities(&self) -> Option<&Capabilities> {
        self.capabilities.as_ref()
    }

    pub fn path_mapper(&self) -> &PathMapper {
        &self.path_mapper
    }

    pub fn set_path_mapper(&mut self, mapper: PathMapper) {
        self.path_mapper = mapper;
    }

    /// Sends a raw DAP request and waits for its matching response, buffering interleaved events.
    pub fn send_request(
        &mut self,
        command: &str,
        arguments: Option<Value>,
    ) -> Result<DapResponse, DapError> {
        let seq = self.next_seq;
        self.next_seq += 1;

        let msg = DapMessage::request(seq, command, arguments);
        self.transport.send(&msg)?;

        loop {
            let incoming = self
                .transport
                .recv()?
                .ok_or_else(|| DapError::UnexpectedEof(format!("response to '{command}'")))?;
            match incoming {
                DapMessage::Response(resp) if resp.request_seq == seq => {
                    if resp.success {
                        return Ok(resp);
                    }
                    return Err(DapError::RequestFailed {
                        command: command.to_string(),
                        message: resp
                            .message
                            .unwrap_or_else(|| "adapter returned success=false".to_string()),
                    });
                }
                DapMessage::Event(ev) => {
                    self.pending_events.push_back(ev);
                }
                DapMessage::Response(_) | DapMessage::Request(_) => {
                    // Ignore out-of-band responses or reverse-requests in synchronous mode.
                }
            }
        }
    }

    /// Drains all buffered DAP events received during prior requests.
    pub fn drain_events(&mut self) -> Vec<DapEvent> {
        self.pending_events.drain(..).collect()
    }

    /// Returns the next queued event, or reads from the transport until an event arrives.
    pub fn next_event(&mut self) -> Result<Option<DapEvent>, DapError> {
        if let Some(ev) = self.pending_events.pop_front() {
            return Ok(Some(ev));
        }
        loop {
            match self.transport.recv()? {
                None => return Ok(None),
                Some(DapMessage::Event(ev)) => return Ok(Some(ev)),
                Some(_) => continue,
            }
        }
    }

    /// Waits for a specific DAP event by name (e.g. `"stopped"`, `"initialized"`, `"terminated"`).
    pub fn wait_for_event(&mut self, event_name: &str) -> Result<DapEvent, DapError> {
        if let Some(pos) = self
            .pending_events
            .iter()
            .position(|ev| ev.event == event_name)
        {
            return Ok(self.pending_events.remove(pos).expect("valid index"));
        }
        loop {
            match self.transport.recv()? {
                None => {
                    return Err(DapError::UnexpectedEof(format!("DAP event '{event_name}'")));
                }
                Some(DapMessage::Event(ev)) => {
                    if ev.event == event_name {
                        return Ok(ev);
                    }
                    self.pending_events.push_back(ev);
                }
                Some(_) => continue,
            }
        }
    }

    /// Parses a DAP `stopped` event into a typed `StoppedEvent`.
    pub fn parse_stopped_event(event: &DapEvent) -> Option<StoppedEvent> {
        if event.event != "stopped" {
            return None;
        }
        event
            .body
            .clone()
            .and_then(|v| serde_json::from_value(v).ok())
    }

    /// Parses a DAP `output` event into a typed `OutputEvent`.
    pub fn parse_output_event(event: &DapEvent) -> Option<OutputEvent> {
        if event.event != "output" {
            return None;
        }
        event
            .body
            .clone()
            .and_then(|v| serde_json::from_value(v).ok())
    }

    /// Runs the DAP `initialize` handshake.
    pub fn initialize(&mut self, client_id: &str) -> Result<Capabilities, DapError> {
        let args = json!({
            "clientID": client_id,
            "clientName": "GLCode",
            "adapterID": self.adapter_id,
            "pathFormat": "path",
            "linesStartAt1": true,
            "columnsStartAt1": true,
            "supportsVariableType": true,
            "supportsMemoryReferences": true,
            "supportsInvalidatedEvent": true,
        });
        let resp = self.send_request("initialize", Some(args))?;
        let raw = resp.body.unwrap_or_else(|| json!({}));
        let mut caps: Capabilities = serde_json::from_value(raw.clone()).unwrap_or_default();
        caps.raw = raw;
        self.capabilities = Some(caps.clone());
        Ok(caps)
    }

    /// Sends DAP `launch` with adapter-specific launch arguments.
    pub fn launch(&mut self, launch_args: Value) -> Result<Option<Value>, DapError> {
        let resp = self.send_request("launch", Some(launch_args))?;
        Ok(resp.body)
    }

    /// Sends DAP `attach` with adapter-specific attach arguments.
    pub fn attach(&mut self, attach_args: Value) -> Result<Option<Value>, DapError> {
        let resp = self.send_request("attach", Some(attach_args))?;
        Ok(resp.body)
    }

    /// Sets source breakpoints for a local file (automatically mapped through `PathMapper`).
    pub fn set_breakpoints(
        &mut self,
        local_path: &Path,
        breakpoints: &[SourceBreakpoint],
    ) -> Result<Vec<VerifiedBreakpoint>, DapError> {
        let remote_path = self.path_mapper.to_remote(local_path);
        let args = json!({
            "source": {
                "path": remote_path,
                "name": local_path.file_name().and_then(|n| n.to_str()),
            },
            "breakpoints": breakpoints,
        });
        let resp = self.send_request("setBreakpoints", Some(args))?;
        let list = resp
            .body
            .and_then(|b| b.get("breakpoints").cloned())
            .unwrap_or_else(|| json!([]));
        Ok(serde_json::from_value(list)?)
    }

    /// Configures exception breakpoint filters.
    pub fn set_exception_breakpoints(&mut self, filters: &[String]) -> Result<(), DapError> {
        let args = json!({ "filters": filters });
        self.send_request("setExceptionBreakpoints", Some(args))?;
        Ok(())
    }

    /// Signals end of initial breakpoint configuration.
    pub fn configuration_done(&mut self) -> Result<(), DapError> {
        self.send_request("configurationDone", None)?;
        Ok(())
    }

    /// Continues execution on `thread_id`. Returns `allThreadsContinued` (defaults to `true`).
    pub fn continue_exec(&mut self, thread_id: i64) -> Result<bool, DapError> {
        let resp = self.send_request("continue", Some(json!({ "threadId": thread_id })))?;
        let all_continued = resp
            .body
            .and_then(|b| b.get("allThreadsContinued").and_then(Value::as_bool))
            .unwrap_or(true);
        Ok(all_continued)
    }

    /// Steps over one line (`next`).
    pub fn next(&mut self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("next", Some(json!({ "threadId": thread_id })))?;
        Ok(())
    }

    /// Steps into a call (`stepIn`).
    pub fn step_in(&mut self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("stepIn", Some(json!({ "threadId": thread_id })))?;
        Ok(())
    }

    /// Steps out of the current frame (`stepOut`).
    pub fn step_out(&mut self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("stepOut", Some(json!({ "threadId": thread_id })))?;
        Ok(())
    }

    /// Pauses execution (`pause`).
    pub fn pause(&mut self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("pause", Some(json!({ "threadId": thread_id })))?;
        Ok(())
    }

    /// Lists active threads (or goroutines under Delve).
    pub fn threads(&mut self) -> Result<Vec<ThreadInfo>, DapError> {
        let resp = self.send_request("threads", None)?;
        let threads = resp
            .body
            .and_then(|b| b.get("threads").cloned())
            .unwrap_or_else(|| json!([]));
        Ok(serde_json::from_value(threads)?)
    }

    /// Retrieves call stack frames for `thread_id`, translating remote paths back to local paths.
    pub fn stack_trace(
        &mut self,
        thread_id: i64,
        start_frame: Option<u32>,
        levels: Option<u32>,
    ) -> Result<Vec<StackFrame>, DapError> {
        let mut args = json!({ "threadId": thread_id });
        if let Some(start) = start_frame {
            args["startFrame"] = json!(start);
        }
        if let Some(lv) = levels {
            args["levels"] = json!(lv);
        }
        let resp = self.send_request("stackTrace", Some(args))?;
        let raw_frames = resp
            .body
            .and_then(|b| b.get("stackFrames").cloned())
            .unwrap_or_else(|| json!([]));
        let mut frames: Vec<StackFrame> = serde_json::from_value(raw_frames)?;
        for frame in &mut frames {
            if let Some(ref mut src) = frame.source {
                if let Some(ref remote) = src.path {
                    let mapped = self.path_mapper.to_local(remote);
                    src.path = Some(mapped.to_string_lossy().into_owned());
                }
            }
        }
        Ok(frames)
    }

    /// Lists variable scopes for a stack frame.
    pub fn scopes(&mut self, frame_id: i64) -> Result<Vec<Scope>, DapError> {
        let resp = self.send_request("scopes", Some(json!({ "frameId": frame_id })))?;
        let raw_scopes = resp
            .body
            .and_then(|b| b.get("scopes").cloned())
            .unwrap_or_else(|| json!([]));
        Ok(serde_json::from_value(raw_scopes)?)
    }

    /// Fetches variables inside a scope or structured variable reference.
    pub fn variables(&mut self, variables_reference: i64) -> Result<Vec<Variable>, DapError> {
        let resp = self.send_request(
            "variables",
            Some(json!({ "variablesReference": variables_reference })),
        )?;
        let raw_vars = resp
            .body
            .and_then(|b| b.get("variables").cloned())
            .unwrap_or_else(|| json!([]));
        Ok(serde_json::from_value(raw_vars)?)
    }

    /// Evaluates a watch/REPL/hover expression in the context of an optional stack frame.
    pub fn evaluate(
        &mut self,
        expression: &str,
        frame_id: Option<i64>,
        context: Option<&str>,
    ) -> Result<EvaluateResult, DapError> {
        let mut args = json!({ "expression": expression });
        if let Some(fid) = frame_id {
            args["frameId"] = json!(fid);
        }
        if let Some(ctx) = context {
            args["context"] = json!(ctx);
        }
        let resp = self.send_request("evaluate", Some(args))?;
        let body = resp
            .body
            .ok_or_else(|| DapError::Protocol("evaluate response missing body".to_string()))?;
        Ok(serde_json::from_value(body)?)
    }

    /// Reads raw debuggee memory (supported by CodeLLDB and Delve).
    pub fn read_memory(
        &mut self,
        memory_reference: &str,
        offset: i64,
        count: u64,
    ) -> Result<MemoryData, DapError> {
        let args = json!({
            "memoryReference": memory_reference,
            "offset": offset,
            "count": count,
        });
        let resp = self.send_request("readMemory", Some(args))?;
        let body = resp
            .body
            .ok_or_else(|| DapError::Protocol("readMemory response missing body".to_string()))?;
        Ok(serde_json::from_value(body)?)
    }

    /// Disassembles instructions around `memory_reference` (supported by CodeLLDB and Delve).
    pub fn disassemble(
        &mut self,
        memory_reference: &str,
        offset: i64,
        instruction_offset: i64,
        instruction_count: u64,
    ) -> Result<Vec<DisassembledInstruction>, DapError> {
        let args = json!({
            "memoryReference": memory_reference,
            "offset": offset,
            "instructionOffset": instruction_offset,
            "instructionCount": instruction_count,
        });
        let resp = self.send_request("disassemble", Some(args))?;
        let raw = resp
            .body
            .and_then(|b| b.get("instructions").cloned())
            .unwrap_or_else(|| json!([]));
        Ok(serde_json::from_value(raw)?)
    }

    /// Sends `disconnect` and shuts down the underlying transport.
    pub fn disconnect(&mut self, terminate_debuggee: bool) -> Result<(), DapError> {
        let args = json!({ "terminateDebuggee": terminate_debuggee });
        let _ = self.send_request("disconnect", Some(args))?;
        self.transport.shutdown();
        Ok(())
    }

    /// Queries non-expensive scopes for `frame`, collects their variables, and maps inline values onto `source_text`.
    pub fn inline_values_for_frame(
        &mut self,
        frame: &StackFrame,
        source_text: &str,
        context_lines_above: u32,
    ) -> Result<Vec<InlineDebugValue>, DapError> {
        let scopes = self.scopes(frame.id)?;
        let mut all_vars = Vec::new();
        for scope in scopes {
            if scope.expensive || scope.variables_reference <= 0 {
                continue;
            }
            let vars = self.variables(scope.variables_reference)?;
            all_vars.extend(vars);
        }
        Ok(extract_inline_debug_values(
            source_text,
            frame.line,
            &all_vars,
            context_lines_above,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::PathMapping;
    use crate::breakpoints::BreakpointManager;
    use crate::protocol::DapTcpListener;
    use std::path::PathBuf;
    use std::thread;

    #[test]
    fn full_mock_framed_dap_session_lifecycle() {
        let listener = DapTcpListener::bind("127.0.0.1:0").expect("bind mock dap server");
        let addr = listener.local_addr().expect("addr");

        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut seq = 100;
            let mut next_seq = || {
                seq += 1;
                seq
            };

            while let Some(msg) = conn.recv().expect("server recv") {
                let DapMessage::Request(req) = msg else {
                    continue;
                };
                match req.command.as_str() {
                    "initialize" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "initialize",
                            Some(json!({
                                "supportsConfigurationDoneRequest": true,
                                "supportsConditionalBreakpoints": true,
                                "supportsReadMemoryRequest": true,
                                "supportsDisassembleRequest": true
                            })),
                        ))
                        .unwrap();
                        conn.send(&DapMessage::event(next_seq(), "initialized", None))
                            .unwrap();
                    }
                    "setBreakpoints" => {
                        let args = req.arguments.unwrap();
                        // Verify Docker path translation reached the mock adapter.
                        assert_eq!(args["source"]["path"], "/app/main.go");
                        let bps = args["breakpoints"].as_array().unwrap();
                        assert_eq!(bps.len(), 1);
                        let line = bps[0]["line"].as_u64().unwrap();
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "setBreakpoints",
                            Some(json!({
                                "breakpoints": [{"id": 1, "verified": true, "line": line}]
                            })),
                        ))
                        .unwrap();
                    }
                    "configurationDone" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "configurationDone",
                            None,
                        ))
                        .unwrap();
                    }
                    "launch" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "launch",
                            None,
                        ))
                        .unwrap();
                        // Emit stopped event immediately as if breakpoint hit.
                        conn.send(&DapMessage::event(
                            next_seq(),
                            "stopped",
                            Some(json!({
                                "reason": "breakpoint",
                                "threadId": 42,
                                "allThreadsStopped": true
                            })),
                        ))
                        .unwrap();
                    }
                    "threads" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "threads",
                            Some(json!({
                                "threads": [
                                    {"id": 42, "name": "goroutine 1 (main)"},
                                    {"id": 43, "name": "goroutine 2 (worker)"}
                                ]
                            })),
                        ))
                        .unwrap();
                    }
                    "stackTrace" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "stackTrace",
                            Some(json!({
                                "stackFrames": [{
                                    "id": 1001,
                                    "name": "computeTotal",
                                    "source": {"name": "main.go", "path": "/app/main.go"},
                                    "line": 5,
                                    "column": 1,
                                    "instructionPointerReference": "0x401000"
                                }]
                            })),
                        ))
                        .unwrap();
                    }
                    "scopes" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "scopes",
                            Some(json!({
                                "scopes": [
                                    {"name": "Locals", "variablesReference": 500, "expensive": false},
                                    {"name": "Globals", "variablesReference": 501, "expensive": true}
                                ]
                            })),
                        ))
                        .unwrap();
                    }
                    "variables" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "variables",
                            Some(json!({
                                "variables": [
                                    {"name": "price", "value": "199", "type": "int", "variablesReference": 0},
                                    {"name": "tax", "value": "20", "type": "int", "variablesReference": 0},
                                    {"name": "total", "value": "219", "type": "int", "variablesReference": 0}
                                ]
                            })),
                        ))
                        .unwrap();
                    }
                    "evaluate" => {
                        let expr = req.arguments.unwrap()["expression"]
                            .as_str()
                            .unwrap()
                            .to_string();
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "evaluate",
                            Some(json!({
                                "result": format!("eval({expr}) = 438"),
                                "type": "int",
                                "variablesReference": 0
                            })),
                        ))
                        .unwrap();
                    }
                    "readMemory" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "readMemory",
                            Some(json!({
                                "address": "0x401000",
                                "unreadableBytes": 0,
                                "data": "kJCQkA=="
                            })),
                        ))
                        .unwrap();
                    }
                    "disassemble" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "disassemble",
                            Some(json!({
                                "instructions": [{
                                    "address": "0x401000",
                                    "instructionBytes": "48 89 e5",
                                    "instruction": "mov rbp, rsp",
                                    "symbol": "computeTotal",
                                    "line": 5
                                }]
                            })),
                        ))
                        .unwrap();
                    }
                    "disconnect" => {
                        conn.send(&DapMessage::response_ok(
                            next_seq(),
                            req.seq,
                            "disconnect",
                            None,
                        ))
                        .unwrap();
                        break;
                    }
                    other => panic!("unexpected DAP request: {other}"),
                }
            }
        });

        let transport = DapTransport::connect_tcp(addr).expect("connect");
        let mapper = PathMapper::new(vec![PathMapping::new("/workspace/go-app", "/app")]);
        let mut session = DebugSession::new(transport, "go", mapper);

        // 1. initialize
        let caps = session.initialize("glcode-test").expect("initialize");
        assert!(caps.supports_configuration_done_request);
        assert!(caps.supports_disassemble_request);
        let init_ev = session
            .wait_for_event("initialized")
            .expect("initialized event");
        assert_eq!(init_ev.event, "initialized");

        // 2. setBreakpoints (with PathMapper)
        let local_file = PathBuf::from("/workspace/go-app/main.go");
        let mut bp_mgr = BreakpointManager::new();
        bp_mgr.add_conditional(&local_file, 5, "price > 0");
        let verified = session
            .set_breakpoints(
                &local_file,
                &bp_mgr.source_breakpoints_for_file(&local_file),
            )
            .expect("setBreakpoints");
        assert_eq!(verified.len(), 1);
        assert!(verified[0].verified);
        assert_eq!(verified[0].line, Some(5));
        bp_mgr.apply_verification(&local_file, &verified);
        assert!(bp_mgr.all()[0].verified);

        // 3. configurationDone & launch
        session.configuration_done().expect("configurationDone");
        session
            .launch(json!({"program": "/app/main.go"}))
            .expect("launch");

        // 4. stopped event
        let stopped_raw = session.wait_for_event("stopped").expect("stopped event");
        let stopped = DebugSession::parse_stopped_event(&stopped_raw).expect("parse stopped");
        assert_eq!(stopped.reason, "breakpoint");
        assert_eq!(stopped.thread_id, Some(42));

        // 5. threads / goroutines
        let threads = session.threads().expect("threads");
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].name, "goroutine 1 (main)");

        // 6. stackTrace (verifying remote -> local mapping)
        let frames = session.stack_trace(42, None, Some(10)).expect("stackTrace");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].name, "computeTotal");
        // Compared as paths: the local side is joined with the host's separator (`\` on Windows).
        assert_eq!(
            frames[0]
                .source
                .as_ref()
                .unwrap()
                .path
                .as_deref()
                .map(std::path::Path::new),
            Some(std::path::Path::new("/workspace/go-app/main.go"))
        );

        // 7. scopes, variables & inline debug values
        let source_code = "\
func computeTotal(price int) int {
    tax := price / 10
    total := price + tax // price mentioned in comment too
    // unrelated comment with total
    return total
}";
        let inline = session
            .inline_values_for_frame(&frames[0], source_code, 10)
            .expect("inline values");
        assert_eq!(
            inline,
            vec![
                InlineDebugValue {
                    line: 3,
                    name: "price".into(),
                    value: "199".into(),
                    var_type: Some("int".into()),
                },
                InlineDebugValue {
                    line: 3,
                    name: "tax".into(),
                    value: "20".into(),
                    var_type: Some("int".into()),
                },
                InlineDebugValue {
                    line: 5,
                    name: "total".into(),
                    value: "219".into(),
                    var_type: Some("int".into()),
                },
            ]
        );

        // 8. evaluate, readMemory, disassemble
        let eval = session
            .evaluate("total * 2", Some(frames[0].id), Some("watch"))
            .expect("evaluate");
        assert_eq!(eval.result, "eval(total * 2) = 438");

        let mem = session.read_memory("0x401000", 0, 4).expect("readMemory");
        assert_eq!(mem.data_base64.as_deref(), Some("kJCQkA=="));

        let disasm = session
            .disassemble("0x401000", 0, 0, 1)
            .expect("disassemble");
        assert_eq!(disasm.len(), 1);
        assert_eq!(disasm[0].instruction, "mov rbp, rsp");

        // 9. disconnect
        session.disconnect(true).expect("disconnect");
        server.join().expect("server join");
    }

    #[test]
    fn inline_extractor_respects_identifier_boundaries_and_php_dollar_vars() {
        let php = "\
<?php
$user = fetchUser();
$username = $user->name;
return $username;
";
        let vars = vec![
            Variable {
                name: "$user".into(),
                value: "User#7".into(),
                var_type: Some("User".into()),
                variables_reference: 1,
                evaluate_name: None,
            },
            Variable {
                name: "$username".into(),
                value: "\"alice\"".into(),
                var_type: Some("string".into()),
                variables_reference: 0,
                evaluate_name: None,
            },
        ];

        let inline = extract_inline_debug_values(php, 4, &vars, 10);
        // $user should match line 3 ($user->name), NOT falsely match $username on line 4.
        assert_eq!(inline[0].name, "$user");
        assert_eq!(inline[0].line, 3);
        assert_eq!(inline[1].name, "$username");
        assert_eq!(inline[1].line, 4);
    }
}
