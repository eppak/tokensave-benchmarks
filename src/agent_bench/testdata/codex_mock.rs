//! Standalone local Responses fixture compiled for the offline Codex control.
//! Both the listener and Codex run in the same private network namespace.

use std::env;
use std::error::Error;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::thread;

fn request(listener: &TcpListener) -> Result<(TcpStream, String), String> {
    let (mut socket, _) = listener.accept().map_err(|_| "no request")?;
    let mut input = BufReader::new(&mut socket);
    let mut length = None;
    for line in input.by_ref().lines() {
        let header = line.map_err(|_| "invalid header")?.to_ascii_lowercase();
        if header.is_empty() {
            break;
        }
        if header.starts_with("authorization:") {
            return Err("unexpected authentication header".into());
        }
        if let Some(size) = header.strip_prefix("content-length:") {
            length = size.trim().parse::<usize>().ok();
        }
    }
    let size = length
        .filter(|&n| n <= 1024 * 1024)
        .ok_or("invalid request size")?;
    let mut body = vec![0; size];
    input.read_exact(&mut body).map_err(|_| "short request")?;
    let body = String::from_utf8(body).map_err(|_| "non-JSON request")?;
    Ok((socket, body))
}

fn reply(mut socket: TcpStream, events: &str) -> Result<(), String> {
    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{events}",events.len()).map_err(|_| "failed response".into())
}

fn respond(listener: TcpListener, indexed: bool, expected_guidance: &str) -> Result<(), String> {
    let (mut socket, body) = request(&listener)?;
    let guided = !expected_guidance.is_empty();
    let tool = body.contains(r#""name":"tokensave_search""#);
    let namespace = body.contains(r#""name":"mcp__tokensave""#);
    let rules = body.contains("Before reading source files or scanning a codebase");
    if tool != indexed
        || namespace != indexed
        || rules != guided
        || !body.contains(expected_guidance)
    {
        return Err("unexpected TokenSave tool or rules in the Codex request".into());
    }
    if body.contains(r#""name":"spawn_agent""#) || body.contains(r#""name":"apply_patch""#) {
        return Err("unexpected subagent or editing tool".into());
    }
    if indexed {
        reply(
            socket,
            r#"data: {"type":"response.created","response":{"id":"first","status":"in_progress"}}

data: {"type":"response.output_item.done","item":{"type":"function_call","id":"f1","call_id":"c1","namespace":"mcp__tokensave","name":"tokensave_search","arguments":"{\"query\":\"double\"}"}}

data: {"type":"response.completed","response":{"id":"first","status":"completed","usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}}

"#,
        )?;
        let (second, result) = request(&listener)?;
        if !result.contains("pub fn double") || !result.contains("function_call_output") {
            return Err("missing fixture lookup result".into());
        }
        socket = second;
    }
    reply(
        socket,
        r#"data: {"type":"response.created","response":{"id":"fixture","status":"in_progress"}}

data: {"type":"response.output_item.done","item":{"type":"message","id":"answer","role":"assistant","content":[{"type":"output_text","text":"[\"src/lib.rs::double\"]"}]}}

data: {"type":"response.completed","response":{"id":"fixture","status":"completed","usage":{"input_tokens":60,"input_tokens_details":{"cached_tokens":5},"output_tokens":20,"output_tokens_details":{"reasoning_tokens":2},"total_tokens":80}}}

"#,
    )
}

fn respond_to_credential_control(listener: TcpListener, command: &str) -> Result<(), String> {
    let (socket, body) = request(&listener)?;
    if !body.contains(r#""name":"exec_command""#) || body.contains("mcp__tokensave") {
        return Err("expected native shell with no MCP server".into());
    }
    let first = format!(
        r#"data: {{"type":"response.created","response":{{"id":"probe","status":"in_progress"}}}}

data: {{"type":"response.output_item.done","item":{{"type":"function_call","id":"cmd","call_id":"probe-call","name":"exec_command","arguments":{command}}}}}

data: {{"type":"response.completed","response":{{"id":"probe","status":"completed","usage":{{"input_tokens":10,"output_tokens":5,"total_tokens":15}}}}}}

"#,
    );
    reply(socket, &first)?;
    let (socket, body) = request(&listener)?;
    if !body.contains("function_call_output") {
        return Err("missing native shell result".into());
    }
    reply(
        socket,
        r#"data: {"type":"response.created","response":{"id":"done","status":"in_progress"}}

data: {"type":"response.output_item.done","item":{"type":"message","id":"answer","role":"assistant","content":[{"type":"output_text","text":"Offline permission probe finished."}]}}

data: {"type":"response.completed","response":{"id":"done","status":"completed","usage":{"input_tokens":12,"output_tokens":4,"total_tokens":16}}}

"#,
    )
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let binary = args.next().ok_or("missing Codex program")?;
    let mode = args
        .next()
        .ok_or("missing guidance expectation")?
        .into_string()
        .map_err(|_| "non-UTF-8 guidance expectation")?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let provider = format!(
        "model_providers.fixture={{name=\"fixture\",base_url=\"http://{}/v1\",wire_api=\"responses\",request_max_retries=0,stream_max_retries=0}}",
        listener.local_addr()?
    );
    let server = if mode == "--credential-control" {
        let command = args
            .next()
            .ok_or("missing shell control command")?
            .into_string()
            .map_err(|_| "non-UTF-8 shell control command")?;
        thread::spawn(move || respond_to_credential_control(listener, &command))
    } else if mode == "--mcp-credential-control" {
        thread::spawn(move || respond(listener, true, ""))
    } else {
        // Drop the quotes so this also matches inside Codex's JSON wrapper.
        let expected_guidance = mode
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'))
            .ok_or("expected guidance is not a JSON string")?
            .to_owned();
        thread::spawn(move || respond(listener, !expected_guidance.is_empty(), &expected_guidance))
    };
    let status = Command::new(binary)
        .args(["exec", "-c", "model_provider=\"fixture\"", "-c", &provider])
        .args(args)
        .status()?;
    if !status.success() {
        return Err("Codex exited with an error".into());
    }
    server.join().map_err(|_| "fixture thread panicked")??;
    Ok(())
}
