use std::io::Read;
use std::net::TcpStream as Client;

use iced::futures::StreamExt;

use super::*;
use crate::{App, Message};

fn folder(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("sugento-mcp-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn owner(turn: u64) -> Owner {
    Owner {
        project: 0,
        agent: 1,
        turn,
    }
}

fn token_in(config: &Path) -> String {
    let text = std::fs::read_to_string(config).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    let header = value["mcpServers"][NAME]["headers"]["Authorization"]
        .as_str()
        .unwrap();
    header.strip_prefix("Bearer ").unwrap().to_owned()
}

/// Sends raw HTTP and returns the status and the body.
fn send(port: u16, request: &str) -> (u16, Value) {
    let mut client = Client::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    client.write_all(request.as_bytes()).unwrap();
    let mut reply = String::new();
    client.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or_default())
}

fn post(port: u16, token: &str, body: &str) -> (u16, Value) {
    send(
        port,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    )
}

fn rpc(method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}).to_string()
}

/// Serves on its own thread; each call is answered with its tool's name.
fn serving(server: &Server, listener: TcpListener) {
    let stream = server.serve(listener);
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(stream.for_each(async |call| {
                if let Some(reply) = call.take_reply() {
                    let _ = reply.send(Ok(call.tool.name().to_owned()));
                }
            }));
    });
}

#[test]
fn the_server_speaks_mcp_to_a_known_token_only() {
    let folder = folder("http");
    let (server, listener) = Server::bind(folder.clone()).unwrap();
    serving(&server, listener);
    let port = server.port;
    let pass = server.pass(owner(1)).unwrap();
    let token = token_in(&pass.attach().config);
    assert_eq!(token.len(), 64);

    let init = rpc("initialize", json!({"protocolVersion": "2025-03-26"}));
    let (status, reply) = post(port, &token, &init);
    assert_eq!(status, 200);
    assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(reply["result"]["serverInfo"]["name"], "sugento");

    let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    assert_eq!(post(port, &token, note).0, 202);
    let (_, reply) = post(port, &token, &rpc("tools/list", json!({})));
    assert_eq!(reply["result"]["tools"][0]["name"], "whoami");

    let (_, reply) = post(port, &token, &rpc("tools/call", json!({"name": "whoami"})));
    assert_eq!(reply["result"]["isError"], false);
    assert_eq!(reply["result"]["content"][0]["text"], "whoami");

    // Refused calls say why.
    let (_, reply) = post(port, &token, &rpc("tools/call", json!({"name": "spawn"})));
    assert_eq!(reply["error"]["code"], -32602);
    assert_eq!(reply["error"]["message"], "There is no such tool.");
    let bad = json!({"name": "whoami", "arguments": [1]});
    let (_, reply) = post(port, &token, &rpc("tools/call", bad));
    assert_eq!(reply["result"]["isError"], true);
    let (_, reply) = post(port, &token, &rpc("resources/list", json!({})));
    assert_eq!(reply["error"]["code"], -32601);
    assert_eq!(post(port, &token, "{oops").1["error"]["code"], -32700);
    assert_eq!(post(port, &token, "[]").1["error"]["code"], -32600);

    // No token, a wrong one, and a revoked one.
    let list = rpc("tools/list", json!({}));
    assert_eq!(post(port, "", &list).0, 401);
    assert_eq!(post(port, &"0".repeat(64), &list).0, 401);

    // Only this machine's own name, and no web page.
    let with = |head: &str| {
        let request = format!(
            "POST /mcp HTTP/1.1\r\n{head}\r\nAuthorization: Bearer {token}\r\n\
             Content-Length: 0\r\n\r\n"
        );
        send(port, &request).0
    };
    assert_eq!(with("Host: evil.example"), 403);
    assert_eq!(
        with(&format!(
            "Host: 127.0.0.1:{port}\r\nOrigin: https://evil.example"
        )),
        403
    );

    let get = format!(
        "GET /mcp HTTP/1.1\r\nHost: localhost:{port}\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    assert_eq!(send(port, &get).0, 405);
    let huge = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n\r\n",
        MAX_BODY + 1
    );
    assert_eq!(send(port, &huge).0, 413);

    let config = pass.attach().config;
    drop(pass);
    assert_eq!(post(port, &token, &list).0, 401);
    assert!(!config.exists());

    let log = std::fs::read_to_string(folder.join("calls.log")).unwrap();
    assert!(log.contains("refused: no valid token"));
    assert!(!log.contains(&token));
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn files_a_crash_left_are_removed_at_the_start() {
    let folder = folder("leftover");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("1-1.json"), "old").unwrap();
    std::fs::write(folder.join("calls.log"), "kept").unwrap();
    let _server = Server::bind(folder.clone()).unwrap();
    assert!(!folder.join("1-1.json").exists());
    assert!(folder.join("calls.log").exists());
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_token_is_never_printed() {
    let folder = folder("secret");
    let (server, _listener) = Server::bind(folder.clone()).unwrap();
    let pass = server.pass(owner(1)).unwrap();
    let attach = pass.attach();
    let token = token_in(&attach.config);
    assert!(!format!("{attach:?}").contains(&token));
    assert_eq!(
        attach.token.hide(&format!("Bearer {token}.")),
        "Bearer ***."
    );
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn the_who_may_call_table() {
    let chief = Role::Chief;
    let lead = Role::Lead { repo: 0 };
    let worker = Role::Worker { repo: 0, card: 1 };
    // tool, orchestrator, team lead, worker
    let rows = [(Tool::Whoami, true, true, true)];
    assert_eq!(rows.len(), Tool::ALL.len());
    for (tool, by_chief, by_lead, by_worker) in rows {
        for (role, wanted) in [(&chief, by_chief), (&lead, by_lead), (&worker, by_worker)] {
            assert_eq!(tool.may(role).is_ok(), wanted, "{tool:?} by {role:?}");
        }
    }
}

/// An app with the demo project and a server that is not served: calls are
/// handed to the app directly. The turns' tasks are dropped, so no real tool
/// is started.
fn app(label: &str) -> (App, PathBuf) {
    let mut app = crate::tests::test_app();
    let mut project = crate::demo::state().projects.remove(0);
    for agent in &mut project.agents {
        agent.busy = false;
        agent.inbox.clear();
        agent.cwd = Default::default();
        agent.spec.provider = crate::model::Provider::Claude;
        agent.ready = true;
    }
    app.state.projects = vec![project];
    app.state.current = Some(0);
    let folder = folder(label);
    app.mcp = Some(Server::bind(folder.clone()).unwrap().0);
    (app, folder)
}

/// Starts a turn of the agent and returns its token.
fn start(app: &mut App, id: AgentId) -> Secret {
    app.state.projects[0].deliver(id, "user", "go");
    let _ = app.after_change(0);
    let number = app.turns[&(0, id)].number;
    let server = app.mcp.as_ref().unwrap();
    let config = server
        .folder
        .join(format!("{}-{number}.json", std::process::id()));
    Secret(token_in(&config))
}

fn ask(app: &mut App, token: &Secret, arguments: Value) -> Result<String, String> {
    let (call, mut answer) = Call::new(token.clone(), Tool::Whoami, arguments);
    let _ = app.update(Message::Mcp(call));
    answer.try_recv().unwrap().expect("an answer")
}

#[test]
fn whoami_names_the_caller_from_its_token() {
    let (mut app, folder) = app("whoami");
    let project = &app.state.projects[0];
    let chief = project.chief().unwrap().id;
    let lead = project.lead_of(0).unwrap().id;
    let worker = project
        .agents
        .iter()
        .find(|a| matches!(a.role, Role::Worker { .. }) && !project.archived(a))
        .unwrap();
    let (worker, card, repo) = match worker.role {
        Role::Worker { card, repo } => (worker.id, card, repo),
        _ => unreachable!(),
    };
    let names = |app: &App, id| app.state.projects[0].agent(id).unwrap().name.clone();
    for (id, role, repo, card) in [
        (chief, "orchestrator", None, None),
        (lead, "team lead", Some(0), None),
        (worker, "worker", Some(repo), Some(card)),
    ] {
        let token = start(&mut app, id);
        let answer: Value =
            serde_json::from_str(&ask(&mut app, &token, json!({})).unwrap()).unwrap();
        let repo = repo.map(|r: usize| app.state.projects[0].repos[r].name.clone());
        assert_eq!(answer["address"], names(&app, id));
        assert_eq!(answer["role"], role);
        assert_eq!(answer["repo"], json!(repo));
        assert_eq!(answer["card"], json!(card));
    }
    let token = start(&mut app, chief);
    let why = ask(&mut app, &token, json!({"from": "lead:web"})).unwrap_err();
    assert!(why.contains("`from`"), "{why}");
    let log = std::fs::read_to_string(folder.join("calls.log")).unwrap();
    assert!(log.contains(&format!("{} whoami ok", names(&app, chief))));
    assert!(log.contains("whoami refused:"));
    assert!(!log.contains(&token.0));
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_call_that_waits_while_the_user_presses_stop_is_refused() {
    let (mut app, folder) = app("stop");
    let chief = app.state.projects[0].chief().unwrap().id;
    let token = start(&mut app, chief);
    let number = app.turns[&(0, chief)].number;
    let name = format!("{}-{number}.json", std::process::id());
    let config = app.mcp.as_ref().unwrap().folder.join(name);
    // It passed the door and now waits for the app.
    let (call, mut answer) = Call::new(token.clone(), Tool::Whoami, json!({}));
    let _ = app.update(Message::Stop(chief));
    assert_eq!(app.mcp.as_ref().unwrap().owner(&token), None);
    assert!(!config.exists());
    let _ = app.update(Message::Mcp(call));
    let why = answer.try_recv().unwrap().unwrap().unwrap_err();
    assert!(why.contains("over"), "{why}");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn the_token_ends_with_the_turn_and_a_late_call_is_dropped() {
    let (mut app, folder) = app("end");
    let chief = app.state.projects[0].chief().unwrap().id;
    let token = start(&mut app, chief);
    // The caller gave up: nothing is carried out.
    let (call, answer) = Call::new(token.clone(), Tool::Whoami, json!({}));
    drop(answer);
    assert!(call.take_reply().is_none());

    let number = app.turns[&(0, chief)].number;
    let _ = app.on_run(
        0,
        chief,
        number,
        crate::runner::RunEvent::Finished { error: None },
    );
    assert_eq!(app.mcp.as_ref().unwrap().owner(&token), None);
    assert!(ask(&mut app, &token, json!({})).is_err());
    let _ = std::fs::remove_dir_all(folder);
}
