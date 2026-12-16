use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use super::*;
use crate::main_host;
use crate::mcp_host::catalog::groups::document::{
    create_doc_from_content, create_doc_from_source,
};
use crate::services::mcp_oauth::{
    issue_for_device, issue_for_slot, revoke_for_device, revoke_for_slot, OAuthError, Slot,
    TicketHandle,
};
use crate::test_support::TestSandbox;
use rmcp::{
    ServiceExt,
    model::{
        CallToolRequestParams, ClientCapabilities, ClientInfo, Implementation,
    },
    transport::{
        StreamableHttpClientTransport,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};

fn ephemeral_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral")
        .local_addr()
        .expect("local addr")
        .port()
}

fn http_get(url: &str) -> (u16, String) {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("http client");
    let response = client.get(url).send().expect("GET");
    let status = response.status().as_u16();
    let body = response.text().expect("body");
    (status, body)
}

fn http_post_json(url: &str, body: &str) -> (u16, String, Option<String>) {
    http_post_json_auth(url, body, None, None)
}

fn http_post_json_auth(
    url: &str,
    body: &str,
    authorization: Option<&str>,
    session_id: Option<&str>,
) -> (u16, String, Option<String>) {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("http client");
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(body.to_string());
    if let Some(authorization) = authorization {
        request = request.header("Authorization", authorization);
    }
    if let Some(session_id) = session_id {
        request = request.header("mcp-session-id", session_id);
    }
    let response = request.send().expect("POST");
    let status = response.status().as_u16();
    let session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let body = response.text().expect("body");
    (status, body, session)
}

fn http_post_www_authenticate(url: &str) -> (u16, Option<String>) {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("http client");
    let response = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(initialize_body("t4-www-authenticate"))
        .send()
        .expect("POST");
    let status = response.status().as_u16();
    let www = response
        .headers()
        .get(reqwest::header::WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    (status, www)
}

fn issue_live_ticket(slot: &str) -> TicketHandle {
    issue_for_slot(Slot::parse(slot).expect("registered slot")).expect("issue live ticket")
}

fn bearer(ticket: &TicketHandle) -> String {
    format!("Bearer {}", ticket.as_str())
}

fn authed_transport_config(
    url: String,
    ticket: &TicketHandle,
) -> StreamableHttpClientTransportConfig {
    StreamableHttpClientTransportConfig::with_uri(url).auth_header(ticket.as_str().to_string())
}

async fn run_initialize_and_list_tools_authed(
    port: u16,
    slot: &str,
    ticket: &TicketHandle,
) -> Result<Vec<String>, CloseGateError> {
    let url = format!("http://127.0.0.1:{port}/mcp/{slot}");
    let transport = StreamableHttpClientTransport::from_config(authed_transport_config(url, ticket));
    let client_info = ClientInfo::new(
        ClientCapabilities::default(),
        Implementation::new("host-close-gate", "0.1.0"),
    );
    let client = client_info
        .serve(transport)
        .await
        .map_err(|e| CloseGateError::InitializeFailed(format!("{e:#}")))?;
    let tools = client
        .list_tools(Default::default())
        .await
        .map_err(|e| CloseGateError::ToolsListFailed(format!("{e:#}")))?;
    let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();
    let _ = client.cancel().await;
    Ok(names)
}

fn assert_uniform_401(status: u16, body: &str, secret: Option<&str>) {
    assert_eq!(
        status, 401,
        "registered slot must 401 without distinction, body={body}"
    );
    if let Some(secret) = secret {
        assert!(!secret.is_empty(), "ticket secret must be non-empty");
        assert!(!body.contains(secret), "401 must not write ticket secret");
    }
    let lower = body.to_ascii_lowercase();
    assert!(
        !(lower.contains("authorization:")
            && lower.contains("bearer ")
            && !lower.contains("[redacted]")),
        "401 must not write full Authorization, body={body}"
    );
    assert!(
        !body.contains("store_unavailable"),
        "401 must not expose store_unavailable"
    );
    assert!(
        !body.contains("\"rejected\""),
        "401 must not expose rejected"
    );
}

/// Docs tools on `/mcp/spark`.
const DOCS_TOOLS: &[&str] = &[
    "list_workspaces",
    "create_workspace",
    "rename_workspace",
    "list_projects",
    "create_project",
    "update_project",
    "get_doc_digest",
    "get_doc_file",
    "list_doc_categories",
    "create_doc",
    "update_doc",
    "move_doc",
    "delete_doc",
];

/// Docs tools exposed on `/mcp/cursor_ide` and `/mcp/mobile` (channel hard-gate).
const DOCS_TOOLS_NON_SPARK: &[&str] = &[
    "list_workspaces",
    "create_workspace",
    "rename_workspace",
    "list_projects",
    "create_project",
    "update_project",
    "get_doc_digest",
    "get_doc_file",
    "list_doc_categories",
    "create_doc",
    "update_doc",
    "move_doc",
];

const GLOBAL_TOOLS: &[&str] = &["search"];

const SPARK_SLOT: &str = "spark";
const CURSOR_IDE_SLOT: &str = "cursor_ide";

fn spark_expected_tool_names() -> BTreeSet<&'static str> {
    let mut names: BTreeSet<&'static str> = DOCS_TOOLS.iter().copied().collect();
    names.extend(GLOBAL_TOOLS.iter().copied());
    names.insert("get_read_later");
    names
}

fn cursor_ide_expected_tool_names() -> BTreeSet<&'static str> {
    let mut names: BTreeSet<&'static str> = DOCS_TOOLS_NON_SPARK.iter().copied().collect();
    names.extend(GLOBAL_TOOLS.iter().copied());
    names
}

/// Mobile = cursor_ide set with the desktop-only `get_doc_file` swapped for `get_doc_content`.
fn mobile_expected_tool_names() -> BTreeSet<&'static str> {
    let mut names = cursor_ide_expected_tool_names();
    names.remove("get_doc_file");
    names.insert("get_doc_content");
    names
}

/// Slot catalog = every tool any channel can expose (Settings view): spark set plus mobile-only reads.
fn slot_catalog_tool_names() -> BTreeSet<&'static str> {
    let mut names = spark_expected_tool_names();
    names.insert("get_doc_content");
    names
}

fn names_of(tools: &[ToolDescriptor]) -> BTreeSet<String> {
    tools.iter().map(|t| t.name.clone()).collect()
}

fn plant_todo_migration_gate() {
    // Path fixture only — todo_task service (and MIGRATION_GATE_FILE) removed in t8.
    let root = crate::config::paths::todo_tasks_dir().expect("todo dir");
    fs::create_dir_all(&root).expect("todo root");
    fs::write(root.join(".migration_gate_passed"), b"ok\n").expect("plant migration gate");
}

fn plant_empty_notes_index() {
    let root = crate::config::paths::workspaces_root().expect("workspaces dir");
    fs::create_dir_all(&root).expect("workspaces root");
}

/// Boundary: Cargo must pin `rmcp` on the 3.1.x line (decision verify point 3.1.0).
#[test]
fn cargo_toml_pins_rmcp_to_3_1_x() {
    let manifest = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    let rmcp_line = manifest
        .lines()
        .find(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with("rmcp ") || trimmed.starts_with("rmcp=")
        })
        .expect("Cargo.toml must declare an rmcp dependency");
    assert!(
        rmcp_line.contains("3.1."),
        "rmcp must be pinned to 3.1.x, got: {rmcp_line}"
    );
    assert!(
        !rmcp_line.contains("version = \"4.")
            && !rmcp_line.contains("version = \"2.")
            && !rmcp_line.contains("version = \"1."),
        "rmcp must not resolve to a non-3.1 major line, got: {rmcp_line}"
    );
}

/// Normal: Host MCP listen scaffold binds a localhost socket (ephemeral port in tests).
#[test]
fn start_mcp_listener_binds_localhost_ephemeral_port() {
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("parse bind addr");
    let handle = start_mcp_listener(bind_addr).expect("bind MCP listen scaffold");
    let local = handle.local_addr();
    assert_eq!(local.ip().to_string(), "127.0.0.1");
    assert_ne!(local.port(), 0, "OS must assign a concrete port");

    TcpStream::connect_timeout(&local, Duration::from_millis(500))
        .expect("listener must accept TCP connections while handle is alive");

    drop(handle);

    // Port must be releasable after drop (best-effort; brief settle for OS).
    std::thread::sleep(Duration::from_millis(50));
    let rebind = std::net::TcpListener::bind(local);
    assert!(
        rebind.is_ok(),
        "dropping McpRuntimeHandle must release the listen socket: {rebind:?}"
    );
}

/// Normal: Streamable HTTP service is nested under `/mcp/<scene_slot>` and reachable.
#[test]
fn streamable_http_nested_under_mcp_scene_slot_is_reachable() {
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("parse bind addr");
    let nest_path = "/mcp/spark";
    let handle = start_mcp_listener(bind_addr).expect("start nested MCP scaffold");
    let local = handle.local_addr();
    let ticket = issue_live_ticket(SPARK_SLOT);
    let auth = bearer(&ticket);

    // Minimal HTTP probe: a POST to the nested MCP path must get an HTTP response
    // (status line), proving the nest mount is live — not connection-refused / bare TCP.
    let mut stream = TcpStream::connect_timeout(&local, Duration::from_millis(500))
        .expect("connect to MCP listener");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t1-scaffold","version":"0.0.1"}}}"#;
    let req = format!(
        "POST {nest_path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: {auth}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        local.port(),
        body.len()
    );
    stream.write_all(req.as_bytes()).expect("write HTTP request");

    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf);
    let response = String::from_utf8_lossy(&buf);
    assert!(
        response.starts_with("HTTP/1."),
        "nested MCP path must return an HTTP response, got: {response:?}"
    );
    assert!(
        !response.starts_with("HTTP/1.1 404"),
        "nested path {nest_path} must be mounted (not 404), got: {response:?}"
    );
}

/// Normal: GET /health returns JSON with ok:true and non-empty mcp (Node contract).
#[test]
fn get_health_returns_ok_true_and_nonempty_mcp() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let handle =
        start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start embedded MCP runtime");
    let local = handle.local_addr();

    let (status, body) = http_get(&format!("http://127.0.0.1:{}/health", local.port()));
    assert_eq!(status, 200, "health status, body={body}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("health JSON");
    assert_eq!(json.get("ok"), Some(&serde_json::Value::Bool(true)));
    let mcp = json
        .get("mcp")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(!mcp.trim().is_empty(), "mcp field must be non-empty, got {json}");

    stop_embedded_mcp_runtime(handle).expect("stop runtime");
}

/// Normal: same Host process can observe Sidecar tiny_http and MCP listen concurrently.
#[test]
fn dual_listen_sidecar_and_mcp_observable_in_same_process() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let http_port = ephemeral_port();
    let http_handle = main_host::start(repo_root, http_port).expect("start sidecar");
    thread::sleep(Duration::from_millis(50));

    let mcp_port = ephemeral_port();
    let mcp_handle = start_embedded_mcp_runtime(McpRuntimeConfig {
        bind_addr: format!("127.0.0.1:{mcp_port}").parse().expect("mcp addr"),
    })
    .expect("start MCP runtime");
    let mcp_local = mcp_handle.local_addr();

    let (sidecar_status, sidecar_body) =
        http_get(&format!("http://127.0.0.1:{http_port}/api/unknown"));
    assert_eq!(
        sidecar_status, 404,
        "Main Host must answer HTTP after start, body={sidecar_body}"
    );

    let (mcp_status, mcp_body) =
        http_get(&format!("http://127.0.0.1:{}/health", mcp_local.port()));
    assert_eq!(mcp_status, 200, "mcp health body={mcp_body}");
    let mcp_json: serde_json::Value = serde_json::from_str(&mcp_body).expect("mcp JSON");
    assert_eq!(mcp_json.get("ok"), Some(&serde_json::Value::Bool(true)));
    assert!(
        mcp_json
            .get("mcp")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
        "mcp health mcp field empty: {mcp_json}"
    );

    stop_embedded_mcp_runtime(mcp_handle).expect("stop MCP");
    main_host::stop(http_handle);
}

/// Normal: Host teardown path can stop/join MCP runtime and release the port.
#[test]
fn stop_embedded_mcp_runtime_joins_and_releases_port() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let handle = start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start");
    let local = handle.local_addr();

    stop_embedded_mcp_runtime(handle).expect("stop/join");
    thread::sleep(Duration::from_millis(50));

    let rebind = TcpListener::bind(local);
    assert!(
        rebind.is_ok(),
        "stop_embedded_mcp_runtime must release listen socket: {rebind:?}"
    );
}

/// Boundary: stopping MCP leaves Sidecar tiny_http thread serving; they are not the same stack.
#[test]
fn stopping_mcp_leaves_sidecar_tiny_http_serving() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let http_port = ephemeral_port();
    let http_handle = main_host::start(repo_root, http_port).expect("start sidecar");
    thread::sleep(Duration::from_millis(50));

    let mcp_port = ephemeral_port();
    let mcp_handle = start_embedded_mcp_runtime(McpRuntimeConfig {
        bind_addr: format!("127.0.0.1:{mcp_port}").parse().expect("mcp addr"),
    })
    .expect("start MCP");

    stop_embedded_mcp_runtime(mcp_handle).expect("stop MCP only");

    let (status, body) = http_get(&format!("http://127.0.0.1:{http_port}/api/unknown"));
    assert_eq!(
        status, 404,
        "Main Host tiny_http must keep serving after MCP stop, body={body}"
    );

    main_host::stop(http_handle);
}

/// Normal: free port → MCP runtime binds and starts (Host :9876 contract shape).
#[test]
fn start_embedded_mcp_runtime_binds_when_port_free() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");

    let handle =
        start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("bind free port");
    assert_eq!(handle.local_addr().ip().to_string(), "127.0.0.1");
    assert_eq!(handle.local_addr().port(), port);

    let (status, body) = http_get(&format!("http://127.0.0.1:{port}/health"));
    assert_eq!(status, 200, "health after bind, body={body}");

    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Exception: MCP bind failure returns Err (fail-closed) with a clear BindFailed error.
#[test]
fn start_embedded_mcp_runtime_fails_closed_when_port_busy() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let _holder = TcpListener::bind(bind_addr).expect("occupy port");

    let err = match start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }) {
        Ok(_) => panic!("busy port must fail closed (no silent dual-listen success)"),
        Err(e) => e,
    };
    assert!(
        matches!(err, McpStartError::BindFailed(_)),
        "bind conflict must be BindFailed, got {err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("MCP bind failed"),
        "error must be clear/prefixed, got {msg:?}"
    );
    assert!(
        msg.len() > "MCP bind failed: ".len(),
        "error must include underlying bind reason, got {msg:?}"
    );
}

/// Normal: `spark` routing table = notes ∪ todo ∪ knowledge.
#[test]
fn build_slot_tool_table_spark_is_notes_todo() {
    let table = build_slot_tool_table(SPARK_SLOT).expect("spark registered");
    assert_eq!(table.scene_slot, SPARK_SLOT);
    assert!(!table.tools.is_empty());

    let names: BTreeSet<_> = table.tools.iter().map(|t| t.name.as_str()).collect();
    let expected = slot_catalog_tool_names();
    assert_eq!(names, expected, "spark tools must be notes ∪ todo ∪ knowledge");
    assert!(
        !names.contains("get_notes_selection"),
        "spark must not hang get_notes_selection"
    );
    assert!(
        table.tools.iter().all(|r| r.invoke as usize != 0),
        "every spark tool must bind an in-process Services invoke"
    );
}

/// Normal: `cursor_ide` routing table = notes ∪ todo ∪ knowledge (SCENE_SLOT_API both true).
#[test]
fn build_slot_tool_table_cursor_ide_matches_node_allowlist() {
    let table = build_slot_tool_table("cursor_ide").expect("cursor_ide registered");
    assert_eq!(table.scene_slot, "cursor_ide");
    assert!(!table.tools.is_empty());

    let names: BTreeSet<_> = table.tools.iter().map(|t| t.name.as_str()).collect();
    let expected = slot_catalog_tool_names();
    assert_eq!(
        names, expected,
        "cursor_ide slot catalog is notes ∪ todo ∪ knowledge"
    );
    assert!(
        table.tools.iter().all(|r| r.invoke as usize != 0),
        "every cursor_ide tool must bind an in-process Services invoke"
    );
}

/// Boundary: spark and cursor_ide both expose notes ∪ todo ∪ knowledge; notes-selection is gone.
#[test]
fn tools_list_spark_and_cursor_ide_are_notes_todo() {
    let wb_names = names_of(&tools_list_for_slot(SPARK_SLOT));
    let ide_names = names_of(&tools_list_for_slot(CURSOR_IDE_SLOT));

    assert!(!wb_names.is_empty());
    assert!(!ide_names.is_empty());
    assert!(
        !wb_names.contains("get_notes_selection"),
        "tools_list_for_slot(spark) must not include get_notes_selection"
    );
    assert!(
        !ide_names.contains("get_notes_selection"),
        "cursor_ide must not include get_notes_selection"
    );
    for tool in DOCS_TOOLS {
        assert!(
            ide_names.contains(*tool),
            "cursor_ide must include notes tool {tool}"
        );
        assert!(
            wb_names.contains(*tool),
            "spark must include notes tool {tool}"
        );
    }
    for tool in GLOBAL_TOOLS {
        assert!(
            ide_names.contains(*tool),
            "cursor_ide must include global tool {tool}"
        );
        assert!(
            wb_names.contains(*tool),
            "spark must include global tool {tool}"
        );
    }
    assert_eq!(
        wb_names, ide_names,
        "spark and cursor_ide now share notes ∪ todo ∪ knowledge ∪ global"
    );
}

#[test]
fn mcp_tools_list_publishes_descriptions_schemas_and_mutation_hints() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let handle = start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start");
    let local = handle.local_addr();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio");

    let list_tools = |slot: &str, ticket: TicketHandle| {
        let slot = slot.to_string();
        let port = local.port();
        async move {
            let url = format!("http://127.0.0.1:{port}/mcp/{slot}");
            let transport = StreamableHttpClientTransport::from_config(authed_transport_config(url, &ticket));
            let client = ClientInfo::new(
                ClientCapabilities::default(),
                Implementation::new("tool-contract-test", "0.1.0"),
            )
            .serve(transport)
            .await
            .expect("initialize");
            let tools = client.list_tools(Default::default()).await.expect("tools/list");
            let _ = client.cancel().await;
            tools.tools
        }
    };

    let spark_ticket = issue_live_ticket(SPARK_SLOT);
    let spark_tools = rt.block_on(list_tools(SPARK_SLOT, spark_ticket.clone()));
    assert_eq!(
        spark_tools.len(),
        spark_expected_tool_names().len(),
        "Spark MCP tool count"
    );
    for tool in &spark_tools {
        assert!(
            tool.description.as_deref().is_some_and(|d| !d.trim().is_empty()),
            "{} needs a model-facing description",
            tool.name
        );
        assert_eq!(
            tool.input_schema["type"], "object",
            "{} needs an object input schema",
            tool.name
        );
        assert!(
            tool.annotations.is_some(),
            "{} needs read/write annotations",
            tool.name
        );
    }

    let notes_tools = rt.block_on(list_tools(SPARK_SLOT, spark_ticket));
    assert_eq!(
        notes_tools.len(),
        spark_expected_tool_names().len(),
        "Spark MCP tool count is notes ∪ todo ∪ knowledge ∪ global"
    );
    for tool in &notes_tools {
        assert!(
            tool.description.as_deref().is_some_and(|d| !d.trim().is_empty()),
            "{} needs a model-facing description",
            tool.name
        );
        assert_eq!(
            tool.input_schema["type"], "object",
            "{} needs an object input schema",
            tool.name
        );
        assert!(
            tool.annotations.is_some(),
            "{} needs read/write annotations",
            tool.name
        );
    }
    let catalog = notes_tools
        .iter()
        .find(|tool| tool.name == "list_projects")
        .expect("list_projects");
    assert_eq!(
        catalog.input_schema.get("required"),
        Some(&serde_json::json!(["workspace_id"])),
        "list_projects must require exactly workspace_id"
    );
    assert!(
        notes_tools.iter().any(|tool| tool.name == "get_doc_file"),
        "note file copy must be hung"
    );
    assert!(
        notes_tools.iter().any(|tool| tool.name == "search"),
        "library search must be hung"
    );
    assert!(
        !notes_tools
            .iter()
            .any(|tool| tool.name.contains("notes_selection")),
        "notes-selection MCP tools are gone"
    );

    stop_embedded_mcp_runtime(handle).expect("stop MCP");
}

/// Exception: unregistered slot yields None (never enters proxy/allowlist handlers).
#[test]
fn build_slot_tool_table_unknown_slot_returns_none() {
    assert!(build_slot_tool_table("__unknown__").is_none());
    assert!(build_slot_tool_table("").is_none());
    assert!(tools_list_for_slot("__unknown__").is_empty());
}

/// Exception: unknown scene_slot hard-rejects at HTTP/routing layer with NO MCP session.
#[test]
fn unknown_scene_slot_http_hard_reject_without_mcp_session() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let handle = start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start");
    let local = handle.local_addr();

    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t3-unknown","version":"0.0.1"}}}"#;
    let (status, body, session) = http_post_json(
        &format!("http://127.0.0.1:{}/mcp/__unknown__", local.port()),
        init,
    );

    assert_eq!(
        status, 404,
        "unknown slot must HTTP hard-reject, body={body}"
    );
    let json: serde_json::Value = serde_json::from_str(&body).expect("reject JSON");
    assert_eq!(
        json.get("error").and_then(|v| v.as_str()),
        Some("unknown_scene_slot"),
        "reject body={body}"
    );
    assert_eq!(
        json.get("scene_slot").and_then(|v| v.as_str()),
        Some("__unknown__")
    );
    assert!(
        session.is_none(),
        "must not establish MCP session for unknown slot, got session={session:?}"
    );
    assert!(
        json.get("result").is_none(),
        "must not return MCP initialize result; got {body}"
    );

    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Exception: bare `/mcp` (no scene_slot) hard-rejects; not a registered isolation surface.
#[test]
fn bare_mcp_path_http_hard_reject_without_mcp_session() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let handle = start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start");
    let local = handle.local_addr();

    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t3-bare","version":"0.0.1"}}}"#;
    let (status, body, session) =
        http_post_json(&format!("http://127.0.0.1:{}/mcp", local.port()), init);

    assert_eq!(status, 404, "bare /mcp must hard-reject, body={body}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("reject JSON");
    assert_eq!(
        json.get("error").and_then(|v| v.as_str()),
        Some("scene_slot_required"),
        "reject body={body}"
    );
    assert!(session.is_none(), "bare /mcp must not create MCP session");

    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Normal: registered slots remain reachable (not only tools/list contract).
#[test]
fn registered_scene_slots_accept_initialize_http() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let handle = start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start");
    let local = handle.local_addr();

    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t3-registered","version":"0.0.1"}}}"#;
    for slot in [SPARK_SLOT, CURSOR_IDE_SLOT, "zcode", "workbuddy", "doubao"] {
        let ticket = issue_live_ticket(slot);
        let auth = bearer(&ticket);
        let (status, body, _) = http_post_json_auth(
            &format!("http://127.0.0.1:{}/mcp/{slot}", local.port()),
            init,
            Some(&auth),
            None,
        );
        assert_ne!(
            status, 404,
            "registered slot {slot} must not hard-reject, body={body}"
        );
        assert_ne!(
            status, 401,
            "registered slot {slot} holding a Live ticket must not 401, body={body}"
        );
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) {
            assert_ne!(
                json.get("error").and_then(|v| v.as_str()),
                Some("unknown_scene_slot"),
                "registered slot {slot} must not return unknown_scene_slot"
            );
        }
    }

    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Observable text from Mapped MCP tool result/error (Node content[0].text).
fn mcp_text_ok(r: &McpToolResult) -> &str {
    &r.content_text
}

fn mcp_text_err(e: &McpToolError) -> &str {
    &e.content_text
}

/// Normal: Sidecar 2xx maps to MCP tool result text (Node: content text = body).
#[test]
fn map_sidecar_success_response_matches_node_adapter_shape() {
    let mapped = map_sidecar_response_to_mcp(200, br#"{"ok":true,"items":[]}"#)
        .expect("2xx must be success");
    assert_eq!(mcp_text_ok(&mapped), r#"{"ok":true,"items":[]}"#);
    let call = mapped_to_call_tool_result(Ok(mapped));
    assert_eq!(call.is_error, Some(false));
    assert_eq!(
        call.content[0].as_text().map(|t| t.text.as_str()),
        Some(r#"{"ok":true,"items":[]}"#)
    );
}

/// Exception: Sidecar non-2xx maps to Node-equivalent tool error `HTTP {status}: {text}`.
#[test]
fn map_sidecar_error_response_matches_node_adapter_shape() {
    let err = map_sidecar_response_to_mcp(404, b"{\"error\":\"missing\"}")
        .expect_err("non-2xx must be tool error");
    assert_eq!(
        mcp_text_err(&err),
        "HTTP 404: {\"error\":\"missing\"}"
    );
    let call = mapped_to_call_tool_result(Err(err));
    assert_eq!(call.is_error, Some(true));
    assert_eq!(
        call.content[0].as_text().map(|t| t.text.as_str()),
        Some("HTTP 404: {\"error\":\"missing\"}")
    );
}

/// Normal: tools/call reaches L4 Services in-process (no :8765 hop).
#[test]
fn representative_tools_call_per_registered_slot_hits_services() {
    let _sandbox = TestSandbox::new();
    plant_todo_migration_gate();
    plant_empty_notes_index();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    let catalogs = rt
        .block_on(proxy_tool_call(
            SPARK_SLOT,
            SPARK_SLOT,
            "list_projects",
            serde_json::json!({ "workspace_id": crate::test_support::default_workspace().id }),
        ))
        .expect("proxy")
        .expect("notes catalogs succeed");
    let catalog_json: serde_json::Value =
        serde_json::from_str(mcp_text_ok(&catalogs)).expect("catalogs JSON");
    assert!(
        catalog_json.is_object() || catalog_json.is_array(),
        "list_projects must return Services wire, got {}",
        mcp_text_ok(&catalogs)
    );

    let catalogs = rt
        .block_on(proxy_tool_call(
            CURSOR_IDE_SLOT,
            CURSOR_IDE_SLOT,
            "list_projects",
            serde_json::json!({ "workspace_id": crate::test_support::default_workspace().id }),
        ))
        .expect("proxy")
        .expect("notes catalogs succeed");
    let catalog_json: serde_json::Value =
        serde_json::from_str(mcp_text_ok(&catalogs)).expect("catalogs JSON");
    assert!(
        catalog_json.get("projects").is_some(),
        "list_projects must return categories, got {}",
        mcp_text_ok(&catalogs)
    );
}

/// Regression: MCP dispatch must isolate a synchronous search from the
/// async MCP worker; otherwise a blocking client panics the worker.
#[test]
fn proxy_dispatches_search_on_blocking_worker() {
    let _sandbox = TestSandbox::new();
    plant_empty_notes_index();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    let result = rt
        .block_on(proxy_tool_call(
            SPARK_SLOT,
            SPARK_SLOT,
            "search",
            serde_json::json!({ "q": "regression" }),
        ))
        .expect("blocking worker must return a mapped tool result");
    // Sandbox has no search-index.sqlite → Services answer 503 not_indexed,
    // which must surface as a mapped tool error, not an MCP worker panic.
    match result {
        Ok(_) => {}
        Err(err) => assert!(
            mcp_text_err(&err).contains("not_indexed"),
            "unexpected mapped error: {err:?}"
        ),
    }
}

/// Exception: Services `_status` maps to the same MCP error wire as the old HTTP mapper.
#[test]
fn proxy_tool_call_maps_service_error_like_node() {
    let err = map_service_value_to_mcp(serde_json::json!({
        "error": "boom",
        "_status": 500
    }))
    .expect_err("500 → tool error");
    assert_eq!(mcp_text_err(&err), r#"HTTP 500: {"error":"boom"}"#);
}

#[test]
fn move_doc_failure_reaches_the_mcp_client_as_two_field_json() {
    let _sandbox = TestSandbox::new();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let result = rt
        .block_on(proxy_tool_call(
            "codex",
            "codex",
            "move_doc",
            serde_json::json!({
                "id": "00000000000000000000000000000000",
                "target_workspace_id": crate::test_support::default_workspace().id,
                "project_id": "example",
            }),
        ))
        .expect("move_doc is available on the Codex channel");
    let call = mapped_to_call_tool_result(result);
    assert_eq!(call.is_error, Some(false));
    let content = call.content[0].as_text().expect("tool result text");
    let body: serde_json::Value = serde_json::from_str(&content.text).expect("tool result JSON");
    assert_eq!(
        body,
        serde_json::json!({ "ok": false, "message": "Entry not found" })
    );
}

/// Catalog invoke reaches L4; tool dispatch must not hop to Main Host :8765.
#[test]
fn tool_dispatch_is_in_process_services() {
    let proxy = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/mcp_host/server/proxy.rs"
    ));
    assert!(
        !proxy.contains("8765") && !proxy.contains("sidecar_base_url") && !proxy.contains("reqwest"),
        "proxy.rs must dispatch in-process, not HTTP to Main Host"
    );
    assert!(
        !adapter_source().contains("DEFAULT_SIDECAR_BASE_URL"),
        "MCP Host must not default a Sidecar base URL"
    );
    let catalog = crate::test_support::read_rs_dir(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/mcp_host/catalog/groups"
    ));
    assert!(
        catalog.contains("crate::services::docs")
            && catalog.contains("crate::services::message_center"),
        "catalog invoke must call L4 Services"
    );
}

/// Close-gate dual listen on ephemeral ports; returns `(http, mcp, mcp_port, sidecar_port)`.
fn start_close_gate_dual_listen() -> (main_host::MainHostHandle, McpRuntimeHandle, u16, u16) {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let sidecar_port = ephemeral_port();
    let mcp_port = ephemeral_port();
    let http_handle = main_host::start(repo_root, sidecar_port).expect("start Sidecar");
    thread::sleep(Duration::from_millis(50));
    let mcp_handle = start_embedded_mcp_runtime(McpRuntimeConfig {
        bind_addr: format!("127.0.0.1:{mcp_port}")
            .parse()
            .expect("mcp addr"),
    })
    .expect("start MCP");
    (http_handle, mcp_handle, mcp_port, sidecar_port)
}

/// Normal / V5: same-process dual listen (MCP + Sidecar on ephemeral ports) + registered-slot initialize + tools/list.
#[test]
fn close_gate_smoke_initialize_list_passes_v5_dual_listen_and_session() {
    let (http_handle, mcp_handle, mcp_port, sidecar_port) = start_close_gate_dual_listen();
    let ticket = issue_live_ticket(SPARK_SLOT);

    let dual_listen_observed = observe_dual_listen(mcp_port, sidecar_port)
        .expect("P1 close gate must observe dual listen");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let tool_names = rt
        .block_on(run_initialize_and_list_tools_authed(
            mcp_port,
            SPARK_SLOT,
            &ticket,
        ))
        .expect("P1 close gate must pass before Node spawn hard-cut");

    assert!(
        dual_listen_observed,
        "same-process MCP + Sidecar must be observable"
    );
    assert!(
        !tool_names.is_empty(),
        "tools/list must return at least one tool name"
    );

    stop_embedded_mcp_runtime(mcp_handle).expect("stop MCP");
    main_host::stop(http_handle);
}

/// Boundary: readiness `/health` success ≠ session-level initialize/tools/list (T2/T8 vs T6).
#[test]
fn health_success_is_not_session_level_close_gate_proof() {
    let (http_handle, mcp_handle, mcp_port, _) = start_close_gate_dual_listen();

    let (status, health_body) =
        http_get(&format!("http://127.0.0.1:{mcp_port}/health"));
    assert_eq!(status, 200, "health body={health_body}");
    let health_json: serde_json::Value =
        serde_json::from_str(&health_body).expect("health JSON");
    assert_eq!(
        health_json.get("ok"),
        Some(&serde_json::Value::Bool(true))
    );
    // /health contract has no tools surface — session proof is a separate close-gate step.
    assert!(
        health_json.get("tools").is_none(),
        "health must not carry tools/list payload: {health_json}"
    );

    let ticket = issue_live_ticket(SPARK_SLOT);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let tool_names = rt
        .block_on(run_initialize_and_list_tools_authed(
            mcp_port,
            SPARK_SLOT,
            &ticket,
        ))
        .expect("session close gate");
    assert!(
        !tool_names.is_empty(),
        "session initialize+tools/list is the close-gate proof, not /health alone"
    );

    stop_embedded_mcp_runtime(mcp_handle).expect("stop MCP");
    main_host::stop(http_handle);
}

/// Exception / T7: after V5 close gate, P2 hard-cut must remove Node spawn lifecycle paths.
#[test]
fn p2_hard_cut_must_remove_node_spawn_lifecycle_paths() {
    let lib_src = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"));
    for needle in [
        "fn try_spawn_knowledge_mcp(",
        "fn try_spawn_knowledge_mcp_with_port(",
        "fn try_spawn_knowledge_mcp_with_port_and_node(",
        "struct KnowledgeMcpProcess",
        "packages/knowledge-mcp/index.mjs",
    ] {
        assert!(
            !lib_src.contains(needle),
            "T7 P2 hard-cut: Node spawn path `{needle}` must be removed from Host lib.rs (V1)"
        );
    }
}

/// Exception: unregistered slot cannot satisfy the close gate.
#[test]
fn close_gate_smoke_rejects_unregistered_slot() {
    let (http_handle, mcp_handle, _, _) = start_close_gate_dual_listen();

    let err = close_gate_smoke_initialize_list("__unknown__")
        .expect_err("unregistered slot must fail close gate");
    match err {
        CloseGateError::UnregisteredSlot(slot) => assert_eq!(slot, "__unknown__"),
        other => panic!("expected UnregisteredSlot, got {other:?}"),
    }

    stop_embedded_mcp_runtime(mcp_handle).expect("stop MCP");
    main_host::stop(http_handle);
}


/// T10 / V4: Node `packages/knowledge-mcp/index.mjs` must not remain a runtime SSOT.
#[test]
fn p3_t10_knowledge_mcp_package_not_runtime_ssot() {
    let index = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../packages/knowledge-mcp/index.mjs");
    assert!(
        !index.exists(),
        "T10/V4: packages/knowledge-mcp/index.mjs must be archived/removed (not runtime SSOT); found {}",
        index.display()
    );
    let pkg_json =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../packages/knowledge-mcp/package.json");
    assert!(
        !pkg_json.exists(),
        "T10/V4: packages/knowledge-mcp must not remain as an installable runtime package"
    );
}

/// T10 / V2+V3: dual-slot tools/list + representative tools/call + unknown-slot hard-fail
/// against Host MCP on an ephemeral port (Sidecar fixture stays process-independent).
#[test]
fn p3_t10_host_dual_slot_list_call_and_unknown_hard_fail_smoke() {
    // Main Host fixture: independent listen on an ephemeral port with migration gate planted.
    let sandbox = TestSandbox::new();
    let wb = sandbox.spark_root();
    let todo_root = wb.join("todo_tasks");
    fs::create_dir_all(&todo_root).expect("mkdir todo_tasks");
    fs::write(todo_root.join(".migration_gate_passed"), b"ok\n").expect("plant migration gate");
    let notes = sandbox.data_dir().join("notes");
    fs::create_dir_all(&notes).expect("notes");

    let sidecar_port = ephemeral_port();
    let mcp_port = ephemeral_port();
    let http_handle =
        main_host::start(sandbox.config_dir().to_path_buf(), sidecar_port)
            .expect("start Sidecar on ephemeral port independent of MCP");
    thread::sleep(Duration::from_millis(50));
    let mcp_handle = start_embedded_mcp_runtime(McpRuntimeConfig {
        bind_addr: format!("127.0.0.1:{mcp_port}")
            .parse()
            .expect("mcp addr"),
    })
    .expect("start Host MCP on ephemeral port");

    let (sidecar_status, _) = http_get(&format!(
        "http://127.0.0.1:{sidecar_port}/api/unknown"
    ));
    assert_eq!(
        sidecar_status, 404,
        "T10: Main Host HTTP must be independently observable on its port"
    );

    let (mcp_health_status, mcp_health_body) =
        http_get(&format!("http://127.0.0.1:{mcp_port}/health"));
    assert_eq!(
        mcp_health_status, 200,
        "T10: Host MCP /health must succeed, body={mcp_health_body}"
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio");

    let spark_ticket = issue_live_ticket(SPARK_SLOT);
    let spark_names = rt
        .block_on(run_initialize_and_list_tools_authed(
            mcp_port,
            SPARK_SLOT,
            &spark_ticket,
        ))
        .expect("spark tools/list on Host MCP");
    for tool in DOCS_TOOLS {
        assert!(
            spark_names.iter().any(|n| n == *tool),
            "T10/V2: spark missing notes tool {tool}"
        );
    }

    let ide_ticket = issue_live_ticket(CURSOR_IDE_SLOT);
    let ide_names = rt
        .block_on(run_initialize_and_list_tools_authed(
            mcp_port,
            CURSOR_IDE_SLOT,
            &ide_ticket,
        ))
        .expect("cursor_ide tools/list on Host MCP");
    for tool in DOCS_TOOLS_NON_SPARK {
        assert!(
            ide_names.iter().any(|n| n == *tool),
            "T10/V2: cursor_ide missing {tool}; got {ide_names:?}"
        );
    }
    assert!(
        !ide_names.iter().any(|n| n == "delete_doc"),
        "T10/V2: cursor_ide must not expose spark-only delete_doc"
    );
    assert!(
        spark_names.iter().any(|n| n == "get_read_later"),
        "T10/V2: spark must expose get_read_later"
    );
    assert!(
        !ide_names.iter().any(|n| n == "get_read_later"),
        "T10/V2: cursor_ide must not expose spark-only get_read_later"
    );
    assert!(
        !ide_names.iter().any(|n| n == "get_notes_selection"),
        "T10/V2: cursor_ide must not gain notes-selection tools"
    );
    assert!(
        !spark_names.iter().any(|n| n == "get_notes_selection"),
        "T10/V2: spark must not expose get_notes_selection"
    );
    let wb_set: BTreeSet<_> = spark_names.iter().map(String::as_str).collect();
    let ide_set: BTreeSet<_> = ide_names.iter().map(String::as_str).collect();
    assert_eq!(
        wb_set,
        spark_expected_tool_names(),
        "T10/V2: spark tools/list"
    );
    assert_eq!(
        ide_set,
        cursor_ide_expected_tool_names(),
        "T10/V2: cursor_ide tools/list"
    );

    async fn list_and_call(
        port: u16,
        slot: &str,
        ticket: &TicketHandle,
        tool: &str,
        args: serde_json::Value,
    ) -> Result<(Vec<String>, bool, String), String> {
        let url = format!("http://127.0.0.1:{port}/mcp/{slot}");
        let transport = StreamableHttpClientTransport::from_config(authed_transport_config(url, ticket));
        let client_info = ClientInfo::new(
            ClientCapabilities::default(),
            Implementation::new("t10-host-smoke", "0.1.0"),
        );
        let client = client_info
            .serve(transport)
            .await
            .map_err(|e| format!("initialize {slot}: {e:#}"))?;
        let tools = client
            .list_tools(Default::default())
            .await
            .map_err(|e| format!("list_tools {slot}: {e:#}"))?;
        let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();
        let mut params = CallToolRequestParams::new(tool.to_string());
        if let Some(obj) = args.as_object() {
            params.arguments = Some(obj.clone());
        }
        let result = client
            .call_tool(params)
            .await
            .map_err(|e| format!("call_tool {slot}/{tool}: {e:#}"))?;
        let is_error = result.is_error.unwrap_or(false);
        let text = result
            .content
            .first()
            .and_then(|c| c.as_text().map(|t| t.text.clone()))
            .unwrap_or_default();
        let _ = client.cancel().await;
        Ok((names, is_error, text))
    }

    let (_, notes_err, notes_text) = rt
        .block_on(list_and_call(
            mcp_port,
            SPARK_SLOT,
            &spark_ticket,
            "list_projects",
            serde_json::json!({ "workspace_id": crate::test_support::default_workspace().id }),
        ))
        .expect("spark list_projects");
    assert!(
        !notes_err,
        "T10/V2: spark representative tools/call must succeed via Host→Sidecar; got {notes_text}"
    );

    let (_, ide_err, ide_text) = rt
        .block_on(list_and_call(
            mcp_port,
            "cursor_ide",
            &ide_ticket,
            "list_projects",
            serde_json::json!({ "workspace_id": crate::test_support::default_workspace().id }),
        ))
        .expect("cursor_ide list_projects");
    assert!(
        !ide_err,
        "T10/V2: cursor_ide representative tools/call must succeed via Host→Sidecar; got {ide_text}"
    );

    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t10-unknown","version":"0.0.1"}}}"#;
    let (status, body, session) = http_post_json(
        &format!("http://127.0.0.1:{mcp_port}/mcp/__unknown__"),
        init,
    );
    assert_eq!(
        status, 404,
        "T10/V3: unknown slot must HTTP hard-reject on Host MCP, body={body}"
    );
    assert!(
        session.is_none(),
        "T10/V3: unknown slot must not establish MCP session"
    );

    stop_embedded_mcp_runtime(mcp_handle).expect("stop MCP");
    main_host::stop(http_handle);
    drop(sandbox);
}

fn adapter_source() -> &'static str {
    static SRC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SRC.get_or_init(|| {
        crate::test_support::read_rs_dir(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/mcp_host"
        ))
    })
    .as_str()
}

fn source_fn_after<'a>(src: &'a str, fn_name: &str) -> &'a str {
    src.split(&format!("fn {fn_name}"))
        .nth(1)
        .unwrap_or_else(|| panic!("{fn_name} must exist"))
}

fn assert_old_app_slots_unregistered() {
    for slot in ["notes", "todo_task"] {
        assert!(
            build_slot_tool_table(slot).is_none(),
            "old App slot {slot} must not have a tool table"
        );
        assert!(
            tools_list_for_slot(slot).is_empty(),
            "tools_list_for_slot({slot}) must be empty"
        );
        assert!(
            !super::is_registered_scene_slot(slot),
            "is_registered_scene_slot({slot}) must be false"
        );
    }
}

/// Normal: spark tools/list = notes ∪ todo ∪ knowledge.
#[test]
fn tools_list_for_spark_is_notes_todo() {
    let names = names_of(&tools_list_for_slot(SPARK_SLOT));
    let expected: BTreeSet<_> = slot_catalog_tool_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(names, expected, "spark tools/list must be notes ∪ todo ∪ knowledge");
    assert!(!names.contains("get_notes_selection"));
}

/// Normal: REGISTERED_SCENE_SLOTS is only spark + cursor_ide.
#[test]
fn registered_scene_slots_are_only_spark_and_cursor_ide() {
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&SPARK_SLOT));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&"cursor"));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&CURSOR_IDE_SLOT));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&"codex"));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&"claude"));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&"zcode"));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&"workbuddy"));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&"doubao"));
    assert!(!super::REGISTERED_SCENE_SLOTS.contains(&"notes"));
    assert!(!super::REGISTERED_SCENE_SLOTS.contains(&"todo_task"));
    assert!(!super::REGISTERED_SCENE_SLOTS.contains(&"mobile"));
    assert!(super::is_registered_scene_slot(SPARK_SLOT));
    assert!(super::is_registered_scene_slot("cursor"));
    assert!(super::is_registered_scene_slot(CURSOR_IDE_SLOT));
    assert!(super::is_registered_scene_slot("zcode"));
    assert!(super::is_registered_scene_slot("workbuddy"));
    assert!(super::is_registered_scene_slot("doubao"));
}

/// Boundary: get_notes_selection is not hung on spark.
#[test]
fn get_notes_selection_is_not_hung_on_spark() {
    let table = build_slot_tool_table(SPARK_SLOT).expect("spark registered");
    assert!(
        table
            .tools
            .iter()
            .all(|r| r.name != "get_notes_selection"),
        "build_slot_tool_table must not attach notes-selection"
    );

    let src = adapter_source();
    assert!(
        !src.contains("get_notes_selection") && !src.contains("NOTES_SLOT_ONLY_TOOLS"),
        "mcp_host must not mention notes-selection tools"
    );
}

/// Boundary: old App slots have no tool table.
#[test]
fn old_app_slots_have_no_tool_table() {
    assert_old_app_slots_unregistered();
}

/// Exception: spark exposes no MCP write-selection tool.
#[test]
fn spark_slot_has_no_mcp_write_selection_tool() {
    let table = build_slot_tool_table(SPARK_SLOT).expect("spark registered");
    for tool in &table.tools {
        let name = tool.name.to_lowercase();
        let writes_selection = name.contains("notes_selection")
            && (name.contains("put")
                || name.contains("set")
                || name.contains("write")
                || name.contains("update"));
        assert!(
            !writes_selection,
            "must not provide an MCP write-selection tool, found {}",
            tool.name
        );
    }
}

/// Normal: /mcp/spark is mounted and tools/list matches the union surface.
#[test]
fn spark_scene_slot_initialize_lists_union_plus_selection() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let handle = start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start");
    let local = handle.local_addr();

    let ticket = issue_live_ticket(SPARK_SLOT);
    let auth = bearer(&ticket);
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t3-spark","version":"0.0.1"}}}"#;
    let (status, body, _) = http_post_json_auth(
        &format!("http://127.0.0.1:{}/mcp/spark", local.port()),
        init,
        Some(&auth),
        None,
    );
    assert_ne!(
        status, 404,
        "registered spark slot must not hard-reject, body={body}"
    );
    assert_ne!(
        status, 401,
        "registered spark slot holding a Live ticket must not 401, body={body}"
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let names = rt
        .block_on(run_initialize_and_list_tools_authed(
            local.port(),
            SPARK_SLOT,
            &ticket,
        ))
        .expect("spark tools/list");
    let got: BTreeSet<_> = names.iter().map(String::as_str).collect();
    let expected = spark_expected_tool_names();
    assert_eq!(got, expected, "HTTP tools/list for /mcp/spark");

    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Exception: /mcp/notes and /mcp/todo_task hard-reject (not in registered table).
#[test]
fn old_app_slots_http_hard_reject_without_mcp_session() {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let handle = start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start");
    let local = handle.local_addr();

    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t3-old-slots","version":"0.0.1"}}}"#;
    for slot in ["notes", "todo_task"] {
        let (status, body, session) = http_post_json(
            &format!("http://127.0.0.1:{}/mcp/{slot}", local.port()),
            init,
        );
        assert_eq!(
            status, 404,
            "old App slot {slot} must HTTP hard-reject, body={body}"
        );
        let json: serde_json::Value = serde_json::from_str(&body).expect("reject JSON");
        assert_eq!(
            json.get("error").and_then(|v| v.as_str()),
            Some("unknown_scene_slot"),
            "reject body={body}"
        );
        assert!(
            session.is_none(),
            "must not establish MCP session for old slot {slot}"
        );
    }

    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// P4: cursor_ide remains notes four-pack + all todo, original `/api` routes; not App-global.
#[test]
fn p4_cursor_ide_surface_unchanged_notes_plus_todo_original_api() {
    let table = build_slot_tool_table(CURSOR_IDE_SLOT).expect("cursor_ide registered");
    assert_eq!(table.scene_slot, CURSOR_IDE_SLOT);
    assert!(!table.tools.is_empty());

    let names = names_of(&tools_list_for_slot(CURSOR_IDE_SLOT));
    // Slot catalog still includes spark-only tools; channel overlay strips them at listen time.
    let expected: BTreeSet<_> = slot_catalog_tool_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(
        names, expected,
        "cursor_ide slot catalog must stay notes ∪ todo ∪ knowledge (channel hard-gates are separate)"
    );
    assert!(
        !names.contains("get_notes_selection"),
        "cursor_ide must not expose get_notes_selection"
    );
    assert!(
        table.tools.iter().all(|r| r.invoke as usize != 0),
        "cursor_ide tools must bind in-process Services invokes"
    );
}

/// P4: neither slot hangs notes-selection tools.
#[test]
fn p4_notes_selection_tools_are_gone_from_both_slots() {
    let wb = names_of(&tools_list_for_slot(SPARK_SLOT));
    let ide = names_of(&tools_list_for_slot(CURSOR_IDE_SLOT));
    assert!(!wb.contains("get_notes_selection"));
    assert!(!ide.contains("get_notes_selection"));
    assert_eq!(wb, ide);
}

/// P4: unknown / old App slots still hard-reject after spark is registered.
#[test]
fn p4_unregistered_and_old_app_slots_still_hard_reject() {
    assert!(build_slot_tool_table(SPARK_SLOT).is_some());
    assert_old_app_slots_unregistered();
    assert!(build_slot_tool_table("__unknown__").is_none());
    assert!(build_slot_tool_table("").is_none());
    assert!(tools_list_for_slot("__unknown__").is_empty());

    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    let handle = start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start");
    let local = handle.local_addr();

    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"p4-unknown","version":"0.0.1"}}}"#;
    for slot in ["__unknown__", "notes", "todo_task"] {
        let (status, body, session) = http_post_json(
            &format!("http://127.0.0.1:{}/mcp/{slot}", local.port()),
            init,
        );
        assert_eq!(
            status, 404,
            "unregistered slot {slot} must still HTTP hard-reject, body={body}"
        );
        let json: serde_json::Value = serde_json::from_str(&body).expect("reject JSON");
        assert_eq!(
            json.get("error").and_then(|v| v.as_str()),
            Some("unknown_scene_slot"),
            "reject body={body}"
        );
        assert!(
            session.is_none(),
            "unregistered slot {slot} must still not establish an MCP session"
        );
    }

    stop_embedded_mcp_runtime(handle).expect("stop");
}

fn start_ephemeral_mcp() -> McpRuntimeHandle {
    let port = ephemeral_port();
    let bind_addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("bind addr");
    start_embedded_mcp_runtime(McpRuntimeConfig { bind_addr }).expect("start")
}

fn initialize_body(name: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-03-26","capabilities":{{}},"clientInfo":{{"name":"{name}","version":"0.0.1"}}}}}}"#
    )
}

/// Normal: registered spark slot holding that slot's Live ticket enters Streamable HTTP.
#[test]
fn registered_spark_live_ticket_enters_streamable_http() {
    let handle = start_ephemeral_mcp();
    let ticket = issue_live_ticket(SPARK_SLOT);
    let auth = bearer(&ticket);
    let (status, body, session) = http_post_json_auth(
        &format!("http://127.0.0.1:{}/mcp/spark", handle.local_addr().port()),
        &initialize_body("t2-spark-live"),
        Some(&auth),
        None,
    );
    assert_ne!(status, 401, "Live spark ticket must enter StreamableHttpService, body={body}");
    assert_ne!(status, 404, "registered spark must not 404, body={body}");
    let _ = session;
    let names = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio")
        .block_on(run_initialize_and_list_tools_authed(
            handle.local_addr().port(),
            SPARK_SLOT,
            &ticket,
        ))
        .expect("tools/list with Live ticket");
    assert!(
        names.iter().any(|n| n == "list_projects"),
        "spark tools/list must remain available, got {names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "get_all_notes_catalog"),
        "retired tool must not be listed, got {names:?}"
    );
    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Normal: registered cursor_ide slot holding that slot's Live ticket is admitted.
#[test]
fn registered_cursor_ide_live_ticket_enters_streamable_http() {
    let handle = start_ephemeral_mcp();
    let ticket = issue_live_ticket(CURSOR_IDE_SLOT);
    let names = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio")
        .block_on(run_initialize_and_list_tools_authed(
            handle.local_addr().port(),
            CURSOR_IDE_SLOT,
            &ticket,
        ))
        .expect("cursor_ide tools/list with Live ticket");
    assert!(
        names.iter().any(|n| n == "list_projects"),
        "cursor_ide tools/list must remain available, got {names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "get_all_notes_catalog"),
        "retired tool must not be listed, got {names:?}"
    );
    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Normal: GET /health stays exempt, does not consult the ledger, and keeps ok + non-empty mcp.
#[test]
fn get_health_is_exempt_and_does_not_consult_ledger() {
    let _ = revoke_for_slot(Slot::Spark);
    let _ = revoke_for_slot(Slot::CursorIde);
    let handle = start_ephemeral_mcp();
    let (status, body) = http_get(&format!(
        "http://127.0.0.1:{}/health",
        handle.local_addr().port()
    ));
    assert_eq!(status, 200, "health must stay 200 without a ticket, body={body}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("health JSON");
    assert_eq!(json.get("ok"), Some(&serde_json::Value::Bool(true)));
    let mcp = json.get("mcp").and_then(|v| v.as_str()).unwrap_or("");
    assert!(!mcp.trim().is_empty(), "health mcp field must stay non-empty, got {json}");

    let health_fn = source_fn_after(adapter_source(), "health_json")
        .split("async fn bare_mcp_reject")
        .next()
        .expect("health_json body");
    assert!(
        !health_fn.contains("verify_for_slot") && !health_fn.contains("ledger_record"),
        "GET /health must not verify or read the ledger"
    );
    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Normal: adapter only consumes verify_for_slot; it never issues tickets.
#[test]
fn adapter_only_calls_verify_for_slot_and_never_issues() {
    let src = adapter_source();
    assert!(
        src.contains("verify_for_slot"),
        "adapter must call verify_for_slot"
    );
    assert!(
        !src.contains("issue_for_slot"),
        "adapter must not issue tickets"
    );
    assert!(
        !src.contains("rotate_for_slot"),
        "adapter must not rotate tickets"
    );
}

/// Boundary: unknown slot and bare /mcp stay 404 without ledger lookup, session, or verify.
#[test]
fn unknown_and_bare_mcp_stay_404_without_ledger_or_verify() {
    let ticket = issue_live_ticket(SPARK_SLOT);
    let auth = bearer(&ticket);
    let handle = start_ephemeral_mcp();
    let port = handle.local_addr().port();
    let init = initialize_body("t2-unknown-bare");

    for (url, expect_error) in [
        (format!("http://127.0.0.1:{port}/mcp/__unknown__"), "unknown_scene_slot"),
        (format!("http://127.0.0.1:{port}/mcp"), "scene_slot_required"),
    ] {
        let (status, body, session) = http_post_json_auth(&url, &init, Some(&auth), None);
        assert_eq!(status, 404, "must stay 404 without entering verify, body={body}");
        let json: serde_json::Value = serde_json::from_str(&body).expect("reject JSON");
        assert_eq!(
            json.get("error").and_then(|v| v.as_str()),
            Some(expect_error),
            "reject body={body}"
        );
        assert!(session.is_none(), "must not create an MCP session, url={url}");
    }

    let src = adapter_source();
    for (fn_name, stop) in [
        ("bare_mcp_reject", "async fn unknown_scene_slot_reject"),
        ("unknown_scene_slot_reject", "fn mount_slot_service"),
    ] {
        let body = source_fn_after(src, fn_name)
            .split(stop)
            .next()
            .unwrap_or_else(|| panic!("{fn_name} body"));
        assert!(
            !body.contains("verify_for_slot") && !body.contains("ledger_record"),
            "{fn_name} must not consult the ledger"
        );
    }
    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Boundary: every registered-slot HTTP request must carry Authorization; a session cannot replace the ticket.
#[test]
fn registered_slot_session_cannot_replace_ticket() {
    let handle = start_ephemeral_mcp();
    let ticket = issue_live_ticket(SPARK_SLOT);
    let auth = bearer(&ticket);
    let url = format!(
        "http://127.0.0.1:{}/mcp/spark",
        handle.local_addr().port()
    );
    let (status, body, _) = http_post_json_auth(
        &url,
        &initialize_body("t2-session-not-ticket"),
        Some(&auth),
        None,
    );
    assert_ne!(status, 401, "first authed request must pass, body={body}");

    let (status, body, _) = http_post_json_auth(
        &url,
        &initialize_body("t2-session-only"),
        None,
        Some("session-is-not-a-ticket"),
    );
    assert_uniform_401(status, &body, None);
    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Boundary: verify is cut before StreamableHttpService — no session without a ticket.
#[test]
fn verify_is_cut_before_streamable_http_service() {
    let src = adapter_source();
    assert!(
        src.contains("verify_for_slot"),
        "adapter must call verify_for_slot on registered slots"
    );
    let mount = source_fn_after(src, "mount_slot_service")
        .split("fn build_router")
        .next()
        .expect("mount_slot_service body");
    assert!(
        mount.contains("nest_service") || mount.contains("StreamableHttpService"),
        "registered slots still nest StreamableHttpService after the door"
    );

    let handle = start_ephemeral_mcp();
    let (status, body, session) = http_post_json(
        &format!(
            "http://127.0.0.1:{}/mcp/spark",
            handle.local_addr().port()
        ),
        &initialize_body("t2-before-nest"),
    );
    assert_uniform_401(status, &body, None);
    assert!(
        session.is_none(),
        "verify must reject before StreamableHttpService mints a session"
    );
    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Exception: missing, unknown, cross-slot, and revoked tickets are all 401.
#[test]
fn registered_slot_missing_unknown_mismatch_revoked_are_uniform_401() {
    let handle = start_ephemeral_mcp();
    let port = handle.local_addr().port();
    let spark_url = format!("http://127.0.0.1:{port}/mcp/spark");
    let ide_url = format!("http://127.0.0.1:{port}/mcp/cursor_ide");
    let init = initialize_body("t2-reject-cases");

    let (status, body, session) = http_post_json(&spark_url, &init);
    assert_uniform_401(status, &body, None);
    assert!(session.is_none(), "no-ticket request must not mint a session");

    let missing = TicketHandle::from_secret("no-such-ticket");
    let missing_auth = bearer(&missing);
    let (status, body, _) =
        http_post_json_auth(&spark_url, &init, Some(&missing_auth), None);
    assert_uniform_401(status, &body, Some(missing.as_str()));

    let spark = issue_live_ticket(SPARK_SLOT);
    let spark_auth = bearer(&spark);
    let (status, body, _) = http_post_json_auth(&ide_url, &init, Some(&spark_auth), None);
    assert_uniform_401(status, &body, Some(spark.as_str()));

    let live = issue_live_ticket(CURSOR_IDE_SLOT);
    revoke_for_slot(Slot::CursorIde).expect("revoke");
    let revoked_auth = bearer(&live);
    let (status, body, _) = http_post_json_auth(&ide_url, &init, Some(&revoked_auth), None);
    assert_uniform_401(status, &body, Some(live.as_str()));

    stop_embedded_mcp_runtime(handle).expect("stop");
}

#[test]
fn registered_slot_401_www_authenticate_names_resource_metadata() {
    let src = adapter_source();
    let gate = source_fn_after(src, "slot_bearer_gate")
        .split("fn millis")
        .next()
        .expect("slot_bearer_gate body");
    assert!(
        gate.contains("unauthorized_bearer"),
        "401 must be built with WWW-Authenticate"
    );
    assert!(
        !src.contains("7654"),
        "MCP OAuth metadata must not send the client to Gateway 7654"
    );
    assert!(!gate.contains("main_host::"), "gate must not call Main Host");
    assert!(!gate.contains("gateway::"), "gate must not call Gateway");

    let handle = start_ephemeral_mcp();
    let url = format!(
        "http://127.0.0.1:{}/mcp/spark",
        handle.local_addr().port()
    );
    let (status, www) = http_post_www_authenticate(&url);
    assert_eq!(status, 401);
    let www = www.expect("WWW-Authenticate");
    assert!(
        www.to_ascii_lowercase().contains("bearer"),
        "scheme must be Bearer: {www}"
    );
    assert!(
        !www.contains("7654"),
        "401 must not point at Gateway 7654: {www}"
    );
    assert!(
        www.contains("resource_metadata="),
        "401 must name protected-resource metadata: {www}"
    );
    stop_embedded_mcp_runtime(handle).expect("stop");
}

#[test]
fn protected_resource_metadata_is_served_before_bearer_gate() {
    let handle = start_ephemeral_mcp();
    let port = handle.local_addr().port();
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("http client");
    let meta_url = format!(
        "http://127.0.0.1:{port}/.well-known/oauth-protected-resource/mcp/cursor"
    );
    let response = client.get(&meta_url).send().expect("GET metadata");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().expect("metadata json");
    assert_eq!(
        body["resource"],
        format!("http://127.0.0.1:{port}/mcp/cursor")
    );
    assert_eq!(
        body["authorization_servers"][0],
        format!("http://127.0.0.1:{port}")
    );
    assert_eq!(body["bearer_methods_supported"][0], "header");

    let root = client
        .get(format!(
            "http://127.0.0.1:{port}/.well-known/oauth-protected-resource"
        ))
        .send()
        .expect("GET root metadata");
    assert_eq!(root.status().as_u16(), 200);

    let missing = client
        .get(format!(
            "http://127.0.0.1:{port}/.well-known/oauth-protected-resource/mcp/nope"
        ))
        .send()
        .expect("GET unknown slot metadata");
    assert_eq!(missing.status().as_u16(), 404);
    assert!(!missing.text().expect("body").is_empty());

    let (status, www) = http_post_www_authenticate(&format!("http://127.0.0.1:{port}/mcp/cursor"));
    assert_eq!(status, 401);
    let www = www.expect("WWW-Authenticate");
    assert!(
        www.contains(&format!("resource_metadata=\"{meta_url}\"")),
        "401 resource_metadata must match the cursor document: {www}"
    );
    let as_meta = client
        .get(format!(
            "http://127.0.0.1:{port}/.well-known/oauth-authorization-server"
        ))
        .send()
        .expect("GET authorization server");
    assert_eq!(as_meta.status().as_u16(), 200);
    let as_body: serde_json::Value = as_meta.json().expect("authorization server json");
    let origin = format!("http://127.0.0.1:{port}");
    assert_eq!(as_body["issuer"], origin);
    assert_eq!(as_body["authorization_endpoint"], format!("{origin}/oauth/consent"));
    assert_eq!(as_body["token_endpoint"], format!("{origin}/oauth/token"));
    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Exception: both rejected and store_unavailable map to 401 with no reason leak.
#[test]
fn rejected_and_store_unavailable_both_map_to_401() {
    let src = adapter_source();
    assert!(
        src.contains("store_unavailable"),
        "door must handle verify_for_slot store_unavailable as 401"
    );
    assert!(
        src.contains("OAuthError::rejected") || src.contains("rejected"),
        "door must handle verify_for_slot rejected as 401"
    );
    assert!(
        src.contains("UNAUTHORIZED") || src.contains("401"),
        "both verify failures must map to HTTP 401"
    );

    let handle = start_ephemeral_mcp();
    let (status, body, _) = http_post_json(
        &format!(
            "http://127.0.0.1:{}/mcp/spark",
            handle.local_addr().port()
        ),
        &initialize_body("t2-rejected-401"),
    );
    assert_uniform_401(status, &body, None);
    stop_embedded_mcp_runtime(handle).expect("stop");
}

const MOBILE_PATH: &str = "mobile";

fn with_device_sandbox<F: FnOnce()>(test: F) {
    let _sandbox = TestSandbox::new();
    crate::test_support::reset_vault();
    test();
}

fn issue_device_ticket(device_id: &str) -> TicketHandle {
    issue_for_device(device_id, Some("t3-phone")).expect("issue device ticket")
}

async fn list_and_call_mobile(
    port: u16,
    ticket: &TicketHandle,
    tool: &str,
    args: serde_json::Value,
) -> Result<(Vec<String>, bool, String), String> {
    let url = format!("http://127.0.0.1:{port}/mcp/{MOBILE_PATH}");
    let transport = StreamableHttpClientTransport::from_config(authed_transport_config(url, ticket));
    let client_info = ClientInfo::new(
        ClientCapabilities::default(),
        Implementation::new("t3-mobile", "0.1.0"),
    );
    let client = client_info
        .serve(transport)
        .await
        .map_err(|e| format!("initialize mobile: {e:#}"))?;
    let tools = client
        .list_tools(Default::default())
        .await
        .map_err(|e| format!("list_tools mobile: {e:#}"))?;
    let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Some(obj) = args.as_object() {
        params.arguments = Some(obj.clone());
    }
    let result = client
        .call_tool(params)
        .await
        .map_err(|e| format!("call_tool mobile/{tool}: {e:#}"))?;
    let is_error = result.is_error.unwrap_or(false);
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text().map(|t| t.text.clone()))
        .unwrap_or_default();
    let _ = client.cancel().await;
    Ok((names, is_error, text))
}

fn post_mobile_initialize(
    port: u16,
    authorization: Option<&str>,
) -> (u16, String, Option<String>) {
    http_post_json_auth(
        &format!("http://127.0.0.1:{port}/mcp/{MOBILE_PATH}"),
        &initialize_body("t3-mobile"),
        authorization,
        None,
    )
}

/// Normal: REGISTERED_SCENE_SLOTS stays spark + cursor_ide; mobile is not a registered slot.
#[test]
fn t3_registered_scene_slots_exclude_mobile() {
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&SPARK_SLOT));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&"cursor"));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&CURSOR_IDE_SLOT));
    assert!(!super::REGISTERED_SCENE_SLOTS.contains(&MOBILE_PATH));
    assert!(!super::is_registered_scene_slot(MOBILE_PATH));
    assert!(build_slot_tool_table(MOBILE_PATH).is_none());
    assert!(tools_list_for_slot(MOBILE_PATH).is_empty());
}

/// Boundary: do not add a mobile arm to slot registration / build_slot_tool_table; no Slot::Mobile.
#[test]
fn t3_scene_slot_registration_and_tool_table_have_no_mobile_arm() {
    let src = adapter_source();
    assert!(
        !src.contains("SceneSlotApi"),
        "slot layer must not use per-slot business flags"
    );
    assert!(
        !src.contains("include_notes"),
        "tool tables must not gate on include_notes"
    );
    let table = source_fn_after(src, "build_slot_tool_table")
        .split("/// Allowlisted tool names")
        .next()
        .expect("build_slot_tool_table body");
    assert!(
        !table.contains("\"mobile\""),
        "build_slot_tool_table must not grow a mobile arm"
    );
    assert!(
        !src.contains("Slot::Mobile"),
        "adapter must not add Slot::Mobile"
    );
    assert_eq!(Slot::parse(MOBILE_PATH), Err(OAuthError::slot_unknown));
}

/// Boundary: /mcp/mobile is nested before catch-all reject_unknown_slot.
#[test]
fn t3_mcp_mobile_nests_before_unknown_slot_catchall() {
    let src = adapter_source();
    assert!(
        src.contains("/mcp/mobile"),
        "adapter must independently nest /mcp/mobile"
    );
    let build = source_fn_after(src, "build_router")
        .split("fn bearer_secret")
        .next()
        .expect("build_router body");
    let mobile_at = build
        .find("/mcp/mobile")
        .expect("/mcp/mobile must appear in build_router before catch-all");
    let catch_at = build
        .find("/mcp/{scene_slot}")
        .expect("catch-all /mcp/{{scene_slot}} must remain");
    assert!(
        mobile_at < catch_at,
        "/mcp/mobile must nest before catch-all reject_unknown_slot"
    );
    assert!(
        !super::REGISTERED_SCENE_SLOTS.contains(&MOBILE_PATH),
        "mobile must not be written into REGISTERED_SCENE_SLOTS"
    );
}

/// Normal: /mcp/mobile door only calls verify_device_token (not verify_for_slot).
#[test]
fn t3_mcp_mobile_door_only_calls_verify_device_token() {
    let src = adapter_source();
    assert!(
        src.contains("verify_device_token"),
        "/mcp/mobile door must call verify_device_token"
    );
    let registered = source_fn_after(src, "verify_registered_slot")
        .split("async fn slot_bearer_gate")
        .next()
        .expect("verify_registered_slot body");
    assert!(
        registered.contains("verify_for_slot"),
        "registered slots still use verify_for_slot"
    );
    assert!(
        !registered.contains("verify_device_token"),
        "registered-slot door must not switch to verify_device_token"
    );
    for chunk in src.split("fn ") {
        if chunk.contains("verify_device_token(") {
            assert!(
                !chunk.contains("verify_for_slot("),
                "the function that calls verify_device_token must not also call verify_for_slot"
            );
        }
    }
}

/// Normal: MCP still listens on 127.0.0.1 only; T3 does not change /health.
#[test]
fn t3_mcp_stays_loopback_and_health_unchanged() {
    let src = adapter_source();
    assert!(
        !src.contains("0.0.0.0"),
        "MCP must keep listening on 127.0.0.1, not 0.0.0.0"
    );
    let health = source_fn_after(src, "health_json")
        .split("async fn bare_mcp_reject")
        .next()
        .expect("health_json body");
    assert!(
        !health.contains("verify_device_token") && !health.contains("verify_for_slot"),
        "T3 must not change /health to consult tickets"
    );
    assert!(!health.contains("mobile"), "T3 must not change /health");

    let handle = start_ephemeral_mcp();
    assert_eq!(handle.local_addr().ip().to_string(), "127.0.0.1");
    let (status, body) = http_get(&format!(
        "http://127.0.0.1:{}/health",
        handle.local_addr().port()
    ));
    assert_eq!(status, 200, "T3 must not change /health, body={body}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("health JSON");
    assert_eq!(json.get("ok"), Some(&serde_json::Value::Bool(true)));
    let mcp = json.get("mcp").and_then(|v| v.as_str()).unwrap_or("");
    assert!(!mcp.trim().is_empty(), "health mcp field must stay non-empty");
    stop_embedded_mcp_runtime(handle).expect("stop");
}

/// Normal: /mcp/mobile is mounted; a live device ticket is admitted (not catch-all 404).
#[test]
fn t3_mcp_mobile_is_mounted_and_accepts_device_ticket() {
    with_device_sandbox(|| {
        let token = issue_device_ticket("phone-t3-mount");
        let handle = start_ephemeral_mcp();
        assert_eq!(handle.local_addr().ip().to_string(), "127.0.0.1");
        let auth = bearer(&token);
        let (status, body, session) =
            post_mobile_initialize(handle.local_addr().port(), Some(&auth));
        assert_ne!(
            status, 404,
            "/mcp/mobile must be mounted before catch-all, body={body}"
        );
        assert_ne!(
            status, 401,
            "live device ticket must pass the mobile door, body={body}"
        );
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) {
            assert_ne!(
                json.get("error").and_then(|v| v.as_str()),
                Some("unknown_scene_slot"),
                "/mcp/mobile must not fall into reject_unknown_slot, body={body}"
            );
        }
        let _ = session;
        stop_embedded_mcp_runtime(handle).expect("stop");
    });
}

/// Normal: live device ticket lists notes∪todo minus spark-only tools.
#[test]
fn t3_mcp_mobile_tools_match_spark_table() {
    with_device_sandbox(|| {
        let token = issue_device_ticket("phone-t3-tools");
        let handle = start_ephemeral_mcp();
        let names = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio")
            .block_on(run_initialize_and_list_tools_authed(
                handle.local_addr().port(),
                MOBILE_PATH,
                &token,
            ))
            .expect("/mcp/mobile tools/list");
        let got: BTreeSet<_> = names.iter().map(String::as_str).collect();
        let expected = mobile_expected_tool_names();
        assert_eq!(
            got, expected,
            "/mcp/mobile tools = cursor_ide set minus desktop-only (get_doc_file)"
        );
        assert!(
            !got.contains("get_notes_selection"),
            "/mcp/mobile must not include get_notes_selection"
        );
        assert!(
            !got.contains("delete_doc"),
            "/mcp/mobile must not include delete_doc"
        );
        let table = build_channel_tool_table(SPARK_SLOT, MOBILE_PATH).expect("mobile channel");
        let table_names: BTreeSet<_> = table.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(got, table_names);
        assert!(
            build_slot_tool_table(MOBILE_PATH).is_none(),
            "reuse spark table; do not register a mobile table"
        );
        stop_embedded_mcp_runtime(handle).expect("stop");
    });
}

/// Normal: live device ticket can call the full spark tool set through /mcp/mobile.
#[test]
fn t3_live_device_ticket_can_call_full_spark_tools_on_mobile() {
    with_device_sandbox(|| {
        plant_todo_migration_gate();
        plant_empty_notes_index();
        let token = issue_device_ticket("phone-t3-call");
        let handle = start_ephemeral_mcp();
        let port = handle.local_addr().port();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio");

        let default_workspace = crate::test_support::default_workspace().id;
        let cases = [("list_projects", serde_json::json!({ "workspace_id": default_workspace }))];
        for (tool, args) in cases {
            let (names, is_error, text) = rt
                .block_on(list_and_call_mobile(port, &token, tool, args))
                .unwrap_or_else(|e| panic!("mobile must be able to call {tool}: {e}"));
            let got: BTreeSet<_> = names.iter().map(String::as_str).collect();
            assert_eq!(
                got,
                mobile_expected_tool_names(),
                "mobile channel set = cursor_ide set minus desktop-only"
            );
            assert!(!is_error, "mobile {tool} must succeed, got {text}");
            assert!(
                serde_json::from_str::<serde_json::Value>(&text).is_ok(),
                "mobile {tool} must return Services JSON, got {text}"
            );
        }

        stop_embedded_mcp_runtime(handle).expect("stop");
    });
}

/// Exception: spark / cursor_ide slot tickets are rejected on /mcp/mobile.
#[test]
fn t3_slot_tickets_are_rejected_on_mcp_mobile() {
    with_device_sandbox(|| {
        let handle = start_ephemeral_mcp();
        let port = handle.local_addr().port();
        for slot in [Slot::Spark, Slot::CursorIde] {
            let ticket = issue_for_slot(slot).expect("issue slot ticket");
            let auth = bearer(&ticket);
            let (status, body, session) = post_mobile_initialize(port, Some(&auth));
            assert_uniform_401(status, &body, Some(ticket.as_str()));
            assert!(
                session.is_none(),
                "slot ticket must not mint a /mcp/mobile session"
            );
        }
        stop_embedded_mcp_runtime(handle).expect("stop");
    });
}

/// Exception: revoked and missing device tickets are rejected; unbound cannot call tools.
#[test]
fn t3_revoked_missing_and_unbound_cannot_call_mobile_tools() {
    with_device_sandbox(|| {
        let handle = start_ephemeral_mcp();
        let port = handle.local_addr().port();

        let (status, body, session) = post_mobile_initialize(port, None);
        assert_uniform_401(status, &body, None);
        assert!(session.is_none(), "unbound / no ticket must not mint a session");

        let missing = TicketHandle::from_secret("00".repeat(32));
        let missing_auth = bearer(&missing);
        let (status, body, session) = post_mobile_initialize(port, Some(&missing_auth));
        assert_uniform_401(status, &body, Some(missing.as_str()));
        assert!(session.is_none(), "unknown device ticket must not mint a session");

        let live = issue_device_ticket("phone-t3-revoke");
        revoke_for_device("phone-t3-revoke").expect("revoke");
        let revoked_auth = bearer(&live);
        let (status, body, session) = post_mobile_initialize(port, Some(&revoked_auth));
        assert_uniform_401(status, &body, Some(live.as_str()));
        assert!(session.is_none(), "revoked device ticket must not mint a session");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio");
        let err = rt.block_on(run_initialize_and_list_tools_authed(
            port,
            MOBILE_PATH,
            &missing,
        ));
        assert!(
            err.is_err(),
            "unbound / missing ticket must not list or call any mobile tool"
        );

        stop_embedded_mcp_runtime(handle).expect("stop");
    });
}

/// Normal: unchecked tools are omitted from /mcp/mobile tools/list and rejected on call.
#[test]
fn channel_filter_hides_and_rejects_create_note_on_mobile() {
    with_device_sandbox(|| {
        let all = spark_expected_tool_names();
        let enabled: Vec<String> = all
            .iter()
            .copied()
            .filter(|name| *name != "create_doc")
            .map(str::to_string)
            .collect();
        crate::services::settings::mcp_channel_tools::set_enabled("mobile", enabled).expect("save");

        let token = issue_device_ticket("phone-channel-filter");
        let handle = start_ephemeral_mcp();
        let port = handle.local_addr().port();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio");

        let names = rt
            .block_on(run_initialize_and_list_tools_authed(
                port,
                MOBILE_PATH,
                &token,
            ))
            .expect("mobile list");
        let got: BTreeSet<_> = names.iter().map(String::as_str).collect();
        assert!(!got.contains("create_doc"), "unchecked tool must leave list");
        assert!(got.contains("list_projects"));
        assert_ne!(got, all, "mobile list must no longer equal the full table");

        let err = rt.block_on(list_and_call_mobile(
            port,
            &token,
            "create_doc",
            serde_json::json!({"source_path": "/tmp/x.md"}),
        ));
        assert!(
            err.is_err(),
            "call_tool must reject an unchecked mobile tool, got {err:?}"
        );

        stop_embedded_mcp_runtime(handle).expect("stop");
    });
}

/// Plan B: same MCP name, mobile channel invokes create_doc_from_content.
#[test]
fn mobile_channel_create_note_hits_content_api() {
    let table = build_channel_tool_table(SPARK_SLOT, MOBILE_PATH).expect("overlay");
    let create = table
        .tools
        .iter()
        .find(|t| t.name == "create_doc")
        .expect("create_doc");
    assert!(
        invoke_eq(create.invoke, create_doc_from_content),
        "mobile create_doc must invoke create_doc_from_content"
    );
    let required = create.input_schema["required"]
        .as_array()
        .expect("required");
    assert!(required.iter().any(|v| v.as_str() == Some("content")));
    assert!(required.iter().any(|v| v.as_str() == Some("title")));
    assert!(required.iter().any(|v| v.as_str() == Some("digest")));
    assert!(required.iter().any(|v| v.as_str() == Some("source_type")));
    assert!(!required.iter().any(|v| v.as_str() == Some("source_path")));

    let path_table = build_channel_tool_table(SPARK_SLOT, SPARK_SLOT).expect("path");
    let path_create = path_table
        .tools
        .iter()
        .find(|t| t.name == "create_doc")
        .expect("create_doc");
    assert!(
        invoke_eq(path_create.invoke, create_doc_from_source),
        "spark create_doc must invoke create_doc from source_path"
    );
    let path_required = path_create.input_schema["required"]
        .as_array()
        .expect("required");
    assert!(path_required.iter().any(|v| v.as_str() == Some("source_path")));
    assert!(path_required.iter().any(|v| v.as_str() == Some("title")));
    assert!(path_required.iter().any(|v| v.as_str() == Some("digest")));
    assert!(path_required.iter().any(|v| v.as_str() == Some("source_type")));
}

/// Exception: oauth still rejects mobile; T3 failure must not change Slot.
#[test]
fn t3_oauth_still_rejects_mobile_and_does_not_change_slot() {
    assert_eq!(Slot::parse(MOBILE_PATH), Err(OAuthError::slot_unknown));
    let src = adapter_source();
    assert!(!src.contains("Slot::Mobile"));
    assert!(!super::is_registered_scene_slot(MOBILE_PATH));
    let oauth = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/services/mcp_oauth.rs"
    ));
    assert!(
        !oauth.contains("Slot::Mobile"),
        "T3 must not add Slot::Mobile"
    );
}

fn note_content_tool(table: &SlotToolTable) -> &ToolRoute {
    table
        .tools
        .iter()
        .find(|t| t.name == "get_doc_content")
        .expect("get_doc_content")
}

/// Normal: desktop channels expose get_doc_file (not get_doc_content) on the file-copy Services.
#[test]
fn desktop_channels_expose_get_note_file_instead_of_get_note_content() {
    for (slot, channel) in [(SPARK_SLOT, SPARK_SLOT), (CURSOR_IDE_SLOT, CURSOR_IDE_SLOT)] {
        let table = build_channel_tool_table(slot, channel).expect("table");
        assert!(
            table.tools.iter().all(|t| t.name != "get_doc_content"),
            "{channel} must not expose get_doc_content"
        );
        let file = table
            .tools
            .iter()
            .find(|t| t.name == "get_doc_file")
            .unwrap_or_else(|| panic!("{channel} must expose get_doc_file"));
        assert!(
            invoke_eq(file.invoke, crate::services::docs::export_file),
            "{channel} get_doc_file must invoke the file-copy Service"
        );
    }
}

/// Normal: mobile keeps get_doc_content on note_path (absolute path, no body) and has no file copy.
/// Boundary: /mcp/mobile still uses spark scene_slot; the split is by channel, not slot.
#[test]
fn mobile_get_note_content_hits_note_path() {
    assert!(!super::is_registered_scene_slot(MOBILE_PATH));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&SPARK_SLOT));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&"cursor"));
    assert!(super::REGISTERED_SCENE_SLOTS.contains(&CURSOR_IDE_SLOT));

    let mobile = build_channel_tool_table(SPARK_SLOT, MOBILE_PATH).expect("mobile overlay");
    let mobile_tool = note_content_tool(&mobile);
    assert_eq!(mobile_tool.name, "get_doc_content");
    assert!(
        invoke_eq(mobile_tool.invoke, crate::services::docs::get_path),
        "mobile get_doc_content must invoke note_path"
    );
    assert!(
        mobile_tool.description.contains("absolute file path")
            && mobile_tool.description.contains("Does not return file body"),
        "mobile description must say absolute path and no body, got {}",
        mobile_tool.description
    );
    assert!(
        !mobile_tool.description.contains("Stage"),
        "mobile description must not mention Stage: {}",
        mobile_tool.description
    );
    assert!(mobile.tools.iter().all(|t| t.name != "get_doc_file"));
}

/// Product hard-gate: delete_doc only on spark channel.
#[test]
fn delete_note_is_spark_channel_only() {
    let wb = build_channel_tool_table(SPARK_SLOT, SPARK_SLOT).expect("spark");
    assert!(
        wb.tools.iter().any(|t| t.name == "delete_doc"),
        "spark must expose delete_doc"
    );

    let ide = build_channel_tool_table(CURSOR_IDE_SLOT, CURSOR_IDE_SLOT).expect("cursor_ide");
    assert!(
        ide.tools.iter().all(|t| t.name != "delete_doc"),
        "cursor_ide must not list delete_doc"
    );

    let mobile = build_channel_tool_table(SPARK_SLOT, MOBILE_PATH).expect("mobile");
    assert!(
        mobile.tools.iter().all(|t| t.name != "delete_doc"),
        "mobile must not list delete_doc even with scene_slot=spark"
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let err = rt.block_on(proxy_tool_call(
        CURSOR_IDE_SLOT,
        CURSOR_IDE_SLOT,
        "delete_doc",
        serde_json::json!({ "id": "11111111111111111111111111111111" }),
    ));
    assert!(
        err.is_err(),
        "cursor_ide delete_doc must fail allowlist before Services"
    );
}

/// Directory extract: MCP Server is an L1 crate-root module, not under Services.
#[test]
fn crate_registers_mcp_host_as_in_process_module() {
    let lib = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"));
    let services = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/services/mod.rs"
    ));
    assert!(
        lib.contains("pub mod mcp_host"),
        "lib.rs must register MCP Server at crate root"
    );
    assert!(
        !services.contains("pub mod mcp_host"),
        "MCP Server must not remain under services/"
    );
}

/// Boundary: retired names stay gone; digest hangs get_doc_digest on every channel.
#[test]
fn note_content_names_and_digest_route() {
    for (slot, channel, content) in [
        (SPARK_SLOT, SPARK_SLOT, "get_doc_file"),
        (CURSOR_IDE_SLOT, CURSOR_IDE_SLOT, "get_doc_file"),
        (SPARK_SLOT, MOBILE_PATH, "get_doc_content"),
    ] {
        let table = build_channel_tool_table(slot, channel).expect("table");
        assert!(
            table.tools.iter().any(|t| t.name == content),
            "{channel} must expose MCP name {content}"
        );
        assert!(
            table.tools.iter().all(|t| t.name != "get_note_content_by_id"),
            "{channel} must not keep retired name get_note_content_by_id"
        );
        assert!(
            table.tools.iter().all(|t| t.name != "get_note_digest_by_id"),
            "{channel} must not keep retired name get_note_digest_by_id"
        );
        let digest = table
            .tools
            .iter()
            .find(|t| t.name == "get_doc_digest")
            .expect("get_doc_digest");
        assert_eq!(digest.name, "get_doc_digest");
        assert!(
            digest.invoke as usize != 0,
            "{channel} digest must keep a Services invoke"
        );
    }
}

#[path = "mcp_host/ac1.rs"]
mod ac1;

#[path = "mcp_host/request_meta_http.rs"]
mod request_meta_http;

