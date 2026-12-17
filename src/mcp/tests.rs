use std::io::Read;
use std::net::TcpStream as Client;

use iced::futures::StreamExt;

use super::*;
use crate::model::Who;
use crate::runner::RunEvent;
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
    let pass = server.pass(owner(1), Role::Lead { repo: 0 }).unwrap();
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
    // A lead is not shown `report_done`.
    let names: Vec<_> = reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "whoami",
            "send",
            "check_mail",
            "ask",
            "move_card",
            "finish_card",
            "reopen_card",
            "spawn",
            "queue",
            "request_review",
            "sub_issue",
            "set_labels",
            "suggest_column",
            "set_steps",
            "update_step",
            "set_badges",
            "set_fields",
            "set_links",
            "set_status_line",
            "set_progress",
            "set_note",
            "set_emoji",
            "set_accent"
        ]
    );

    let (_, reply) = post(port, &token, &rpc("tools/call", json!({"name": "whoami"})));
    assert_eq!(reply["result"]["isError"], false);
    assert_eq!(reply["result"]["content"][0]["text"], "whoami");

    // Refused calls say why.
    let (_, reply) = post(port, &token, &rpc("tools/call", json!({"name": "merge"})));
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
    // A late call with the revoked token is told plainly, not asked to log in.
    let (status, reply) = post(port, &token, &rpc("tools/call", json!({"name": "whoami"})));
    assert_eq!(status, 200);
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(reply["result"]["content"][0]["text"], OVER);

    let log = std::fs::read_to_string(folder.join("calls.log")).unwrap();
    assert!(log.contains("refused: no valid token"));
    assert!(log.contains("refused: a call with an ended turn's token"));
    assert!(!log.contains(&token));
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn the_repo_servers_are_a_second_file_that_goes_with_the_turn() {
    let folder = folder("project");
    let (server, _listener) = Server::bind(folder.clone()).unwrap();
    let mut pass = server.pass(owner(1), Role::Lead { repo: 0 }).unwrap();
    pass.add_project("{}").unwrap();
    let project = pass.attach().project.unwrap();
    assert_eq!(std::fs::read_to_string(&project).unwrap(), "{}");
    drop(pass);
    assert!(!project.exists());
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
    let pass = server.pass(owner(1), Role::Lead { repo: 0 }).unwrap();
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
    let rows = [
        (Tool::Whoami, true, true, true),
        (Tool::Send, true, true, true),
        (Tool::ReportDone, false, false, true),
        (Tool::CheckMail, true, true, true),
        (Tool::Ask, true, true, true),
        (Tool::MoveCard, true, true, false),
        (Tool::FinishCard, true, true, false),
        (Tool::ReopenCard, true, true, false),
        (Tool::MoveToThread, true, false, false),
        (Tool::NoteDecision, true, false, false),
        (Tool::SetGoal, true, false, false),
        (Tool::Spawn, false, true, false),
        (Tool::Queue, false, true, false),
        (Tool::RequestReview, false, true, false),
        (Tool::SubIssue, false, true, false),
        (Tool::SetLabels, false, true, false),
        (Tool::SetColumns, true, false, false),
        (Tool::AddColumn, true, false, false),
        (Tool::RenameColumn, true, false, false),
        (Tool::MoveColumn, true, false, false),
        (Tool::RemoveColumn, true, false, false),
        (Tool::SuggestColumn, false, true, false),
        (Tool::SetSteps, true, true, true),
        (Tool::UpdateStep, true, true, true),
        (Tool::SetBadges, true, true, true),
        (Tool::SetFields, true, true, true),
        (Tool::SetLinks, true, true, true),
        (Tool::SetStatusLine, true, true, true),
        (Tool::SetProgress, true, true, true),
        (Tool::SetNote, true, true, true),
        (Tool::SetEmoji, true, true, true),
        (Tool::SetAccent, true, true, true),
        (Tool::SetStatus, true, false, false),
        (Tool::AddRepo, true, false, false),
    ];
    assert_eq!(rows.len(), Tool::ALL.len());
    for (tool, by_chief, by_lead, by_worker) in rows {
        for (role, wanted) in [(&chief, by_chief), (&lead, by_lead), (&worker, by_worker)] {
            assert_eq!(tool.may(role).is_ok(), wanted, "{tool:?} by {role:?}");
        }
    }
}

#[test]
fn listed_arguments_match_the_role_and_required_keys_exist() {
    for role in [
        Role::Chief,
        Role::Lead { repo: 0 },
        Role::Worker { repo: 0, card: 1 },
    ] {
        let worker = matches!(role, Role::Worker { .. });
        for entry in listed(&role) {
            let tool = Tool::named(entry["name"].as_str().unwrap()).unwrap();
            let schema = &entry["inputSchema"];
            assert_eq!(schema["type"], "object");
            let props = schema["properties"].as_object().unwrap();
            let required = schema["required"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            for key in required {
                assert!(props.contains_key(key.as_str().unwrap()), "{entry}");
            }
            let full = tool.listing();
            if full["inputSchema"]["properties"].get("card").is_some() && tool != Tool::NoteDecision
            {
                assert_eq!(props.contains_key("card"), !worker);
                assert_eq!(required.iter().any(|key| key == "card"), !worker);
            }
            if tool == Tool::Send {
                assert_eq!(props.contains_key("now"), !worker);
            }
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
    let _ = app.on_run(0, id, number, RunEvent::Tools(true));
    let server = app.mcp.as_ref().unwrap();
    let config = server
        .folder
        .join(format!("{}-{number}.json", std::process::id()));
    Secret(token_in(&config))
}

/// Whose token it is now, as the door stamps a call; none once revoked.
fn stamp_of(app: &App, token: &Secret) -> Owner {
    let none = Owner {
        project: 0,
        agent: 0,
        turn: 0,
    };
    app.mcp
        .as_ref()
        .and_then(|s| s.owner(token))
        .unwrap_or(none)
}

fn ask(app: &mut App, token: &Secret, arguments: Value) -> Result<String, String> {
    let stamp = stamp_of(app, token);
    let (call, mut answer) = Call::new(
        token.clone(),
        "1".to_owned(),
        Tool::Whoami,
        arguments,
        stamp,
    );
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
    let stamp = stamp_of(&app, &token);
    let (call, mut answer) = Call::new(
        token.clone(),
        "1".to_owned(),
        Tool::Whoami,
        json!({}),
        stamp,
    );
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
    let stamp = stamp_of(&app, &token);
    let (call, answer) = Call::new(
        token.clone(),
        "1".to_owned(),
        Tool::Whoami,
        json!({}),
        stamp,
    );
    drop(answer);
    assert!(call.take_reply().is_none());

    let number = app.turns[&(0, chief)].number;
    let _ = app.on_run(0, chief, number, RunEvent::Finished { error: None });
    assert_eq!(app.mcp.as_ref().unwrap().owner(&token), None);
    assert!(ask(&mut app, &token, json!({})).is_err());
    let _ = std::fs::remove_dir_all(folder);
}

/// Calls a tool with a request id of its own.
fn tool(
    app: &mut App,
    token: &Secret,
    id: &str,
    tool: Tool,
    arguments: Value,
) -> Result<String, String> {
    let stamp = stamp_of(app, token);
    let (call, mut answer) = Call::new(token.clone(), id.to_owned(), tool, arguments, stamp);
    let _ = app.update(Message::Mcp(call));
    answer.try_recv().unwrap().expect("an answer")
}

/// The lead of the first repo, a worker of it, and the worker's card.
fn team(app: &mut App) -> (AgentId, AgentId, u64) {
    for item in &mut app.state.projects[0].cards {
        item.done = false;
        item.finished = None;
    }
    let project = &app.state.projects[0];
    let lead = project.lead_of(0).unwrap().id;
    let (worker, card) = project
        .agents
        .iter()
        .filter(|a| !project.archived(a))
        .find_map(|a| match a.role {
            Role::Worker { repo: 0, card } => Some((a.id, card)),
            _ => None,
        })
        .unwrap();
    (lead, worker, card)
}

/// How often the agent's chat has a line containing `text`.
fn told(app: &App, id: AgentId, text: &str) -> usize {
    let agent = app.state.projects[0].agent(id).unwrap();
    let entries = agent.transcript.iter();
    entries.filter(|e| e.text.contains(text)).count()
}

fn done(app: &App, card: u64) -> bool {
    let cards = &app.state.projects[0].cards;
    cards.iter().find(|c| c.id == card).unwrap().done
}

fn end(app: &mut App, id: AgentId, reply: &str) {
    let number = app.turns[&(0, id)].number;
    let _ = app.on_run(0, id, number, RunEvent::Text(reply.to_owned()));
    let _ = app.on_run(0, id, number, RunEvent::Finished { error: None });
}

fn name(app: &App, id: AgentId) -> String {
    app.state.projects[0].agent(id).unwrap().name.clone()
}

#[test]
fn send_delivers_at_once_and_a_repeated_request_only_once() {
    let (mut app, folder) = app("send");
    let (lead, worker, _) = team(&mut app);
    let to = name(&app, lead);
    let token = start(&mut app, worker);
    let message = json!({"to": to, "text": "status-4711"});
    for _ in 0..2 {
        let answer = tool(&mut app, &token, "1", Tool::Send, message.clone());
        assert_eq!(answer.unwrap(), "Done.");
    }
    assert_eq!(told(&app, lead, "status-4711"), 1);
    // Another request with the same words is another message.
    assert!(tool(&mut app, &token, "2", Tool::Send, message).is_ok());
    assert_eq!(told(&app, lead, "status-4711"), 2);

    // Refused in the same turn, with the reason.
    for (arguments, reason) in [
        (json!({"to": to}), "`text` is missing."),
        (json!({"to": to, "text": 5}), "`text` must be text."),
        (
            json!({"to": to, "text": "x", "from": "chief"}),
            "no argument `from`",
        ),
        (
            json!({"to": "worker:999", "text": "x"}),
            "There is no agent",
        ),
    ] {
        let why = tool(&mut app, &token, "3", Tool::Send, arguments).unwrap_err();
        assert!(why.contains(reason), "{why}");
    }
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn report_done_finishes_the_card_once() {
    let (mut app, folder) = app("done");
    let (lead, worker, card) = team(&mut app);
    let token = start(&mut app, worker);
    let report = json!({"outcome": "success", "did": "did-4711", "left": "nothing"});
    let first = tool(&mut app, &token, "1", Tool::ReportDone, report.clone());
    assert_eq!(first.unwrap(), "Done.");
    let second = tool(&mut app, &token, "2", Tool::ReportDone, report);
    assert_eq!(second.unwrap(), "Already recorded.");
    assert!(done(&app, card));
    assert_eq!(told(&app, lead, "did-4711\nLeft: nothing"), 1);

    let token = start(&mut app, lead);
    let report = json!({"outcome": "success", "did": "x"});
    let why = tool(&mut app, &token, "3", Tool::ReportDone, report).unwrap_err();
    assert_eq!(why, "Only workers use `done`.");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn failed_report_done_wakes_the_lead_and_preserves_the_attempt_like_a_block_report() {
    let (mut app, folder) = app("failed-report");
    let (lead, worker, card) = team(&mut app);
    let project = &mut app.state.projects[0];
    project.queue = vec![crate::queue::Item {
        card: Some(card),
        task: "try it".into(),
        failed: 2,
        ..Default::default()
    }];
    project.cards.iter_mut().find(|c| c.id == card).unwrap().pr = None;
    let token = start(&mut app, worker);
    let report = json!({"outcome": "failed", "did": "blocked-4711"});
    tool(&mut app, &token, "1", Tool::ReportDone, report).unwrap();
    let turn = &app.turns[&(0, worker)];
    assert!(matches!(
        turn.used.last(),
        Some(Action::Report { text }) if text == "failed: blocked-4711"
    ));
    assert!(
        app.turns[&(0, lead)]
            .prompt
            .contains("failed: blocked-4711")
    );
    assert!(!done(&app, card));
    // Explicit reports retain the work. Only an unfinished execution
    // failure counts toward the breaker, even if the process then dies.
    let project = &mut app.state.projects[0];
    assert_eq!(crate::queue::attempt_failed(project, card, "exit"), None);
    assert_eq!(project.queue[0].failed, 2);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_lead_ends_moves_and_reopens_a_card_through_tools() {
    let (mut app, folder) = app("cards");
    let (lead, worker, card) = team(&mut app);
    let token = start(&mut app, lead);
    let found = |app: &App| {
        let cards = &app.state.projects[0].cards;
        cards.iter().find(|c| c.id == card).unwrap().marks.clone()
    };
    let moved = json!({"card": card, "column": "Checking", "reason": ""});
    tool(&mut app, &token, "1", Tool::MoveCard, moved).unwrap();
    assert!(found(&app).placed.is_some());

    // A refusal says why and changes nothing.
    let bad = json!({"card": card, "outcome": "gone", "summary": "x"});
    let why = tool(&mut app, &token, "2", Tool::FinishCard, bad).unwrap_err();
    assert!(why.contains("gone"), "{why}");
    let short = json!({"card": card, "outcome": "success"});
    let why = tool(&mut app, &token, "3", Tool::FinishCard, short).unwrap_err();
    assert!(why.contains("summary"), "{why}");
    assert!(found(&app).ended.is_none());

    let end_it = json!({"card": card, "outcome": "success", "summary": "shipped", "column": null});
    for _ in 0..2 {
        let answer = tool(&mut app, &token, "4", Tool::FinishCard, end_it.clone());
        assert_eq!(answer.unwrap(), "Done.");
    }
    assert!(found(&app).ended.is_some());
    // The same card in the block is not tried again, whatever its words, so
    // nothing is refused.
    let block = format!(
        "```sugento\n[{{\"do\":\"finish_card\",\"card\":{card},\"outcome\":\"success\",\"summary\":\"all done\"}},{{\"do\":\"move_card\",\"card\":{card},\"column\":\"Building\"}}]\n```"
    );
    end(&mut app, lead, &block);
    assert_eq!(told(&app, lead, "has already ended"), 0);
    assert_eq!(told(&app, lead, "has ended; use"), 0);
    // It is told in one line why they were left out.
    assert_eq!(told(&app, lead, "Left out of your block"), 1);
    assert_eq!(told(&app, lead, "`finish_card`, `move_card`."), 1);
    let token = start(&mut app, lead);
    let back = json!({"card": card, "reason": "one more thing"});
    tool(&mut app, &token, "5", Tool::ReopenCard, back.clone()).unwrap();
    assert!(found(&app).ended.is_none());

    // The user's stop wins.
    let finish = json!({"card": card, "outcome": "cancelled", "summary": "x"});
    tool(&mut app, &token, "6", Tool::FinishCard, finish).unwrap();
    let agent = app.state.projects[0].agent_mut(worker).unwrap();
    agent.stopped_by_user = true;
    let why = tool(&mut app, &token, "7", Tool::ReopenCard, back).unwrap_err();
    assert!(why.contains("user stopped"), "{why}");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_card_tool_is_refused_for_a_worker_and_for_another_repo() {
    let (mut app, folder) = app("cards-refused");
    let (lead, worker, card) = team(&mut app);
    let project = &app.state.projects[0];
    let other = project.cards.iter().find(|c| c.repo != 0).unwrap().id;
    let before = project.cards.clone();
    let calls = |card: u64| {
        [
            (Tool::MoveCard, json!({"card": card, "column": "Checking"})),
            (
                Tool::FinishCard,
                json!({"card": card, "outcome": "success", "summary": "x"}),
            ),
            (Tool::ReopenCard, json!({"card": card, "reason": "x"})),
        ]
    };
    for (id, card, why) in [
        (worker, card, "Only team leads and the orchestrator"),
        (lead, other, "belongs to another repo"),
    ] {
        let token = start(&mut app, id);
        for (at, (name, arguments)) in calls(card).into_iter().enumerate() {
            let refused = tool(&mut app, &token, &at.to_string(), name, arguments).unwrap_err();
            assert!(refused.contains(why), "{name:?}: {refused}");
        }
    }
    let after = &app.state.projects[0].cards;
    for (a, b) in after.iter().zip(&before) {
        assert_eq!(
            (&a.marks.ended, a.marks.placed),
            (&b.marks.ended, b.marks.placed)
        );
    }
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn the_orchestrator_changes_columns_and_a_worker_its_steps_through_tools() {
    let (mut app, folder) = app("board");
    let (_, worker, card) = team(&mut app);
    let chief = app.state.projects[0].chief().unwrap().id;
    let named = |app: &App, name: &str| {
        let columns = &app.state.projects[0].columns;
        columns.iter().any(|c| c.name == name)
    };

    let token = start(&mut app, chief);
    let add = json!({"name": "Testing", "meaning": "Being tried.", "kind": "review"});
    tool(&mut app, &token, "1", Tool::AddColumn, add.clone()).unwrap();
    assert!(named(&app, "Testing"));
    // A refusal says why, as in the block.
    let why = tool(&mut app, &token, "2", Tool::AddColumn, add).unwrap_err();
    assert!(why.contains("add_column"), "{why}");
    let rename = json!({"column": "Testing", "name": "QA"});
    tool(&mut app, &token, "3", Tool::RenameColumn, rename).unwrap();
    let report = json!({"headline": "Two done", "items": [{"state": "done", "title": "Page", "ref": "#12"}]});
    tool(&mut app, &token, "3a", Tool::SetStatus, report).unwrap();
    let chat = &app.state.projects[0].agent(chief).unwrap().transcript;
    let sent = chat
        .iter()
        .rev()
        .find_map(|entry| entry.report.as_ref())
        .unwrap();
    assert_eq!(sent.headline, "Two done");
    assert_eq!(sent.items.len(), 1);
    let bare = json!({"headline": " "});
    assert!(tool(&mut app, &token, "3b", Tool::SetStatus, bare).is_err());
    tool(
        &mut app,
        &token,
        "4",
        Tool::MoveColumn,
        json!({"column": "QA"}),
    )
    .unwrap();
    assert_eq!(app.state.projects[0].columns[0].name, "QA");
    tool(
        &mut app,
        &token,
        "5",
        Tool::RemoveColumn,
        json!({"column": "QA"}),
    )
    .unwrap();
    assert!(!named(&app, "QA"));

    let token = start(&mut app, worker);
    let steps = json!({"steps": [{"title": "Read"}, {"title": "Write", "state": "doing"}]});
    tool(&mut app, &token, "1", Tool::SetSteps, steps).unwrap();
    let done = json!({"index": 1, "state": "done"});
    tool(&mut app, &token, "2", Tool::UpdateStep, done).unwrap();
    let other = app.state.projects[0]
        .cards
        .iter()
        .find(|c| c.id != card)
        .unwrap()
        .id;
    let theirs = json!({"card": other, "index": 1, "state": "done"});
    assert!(tool(&mut app, &token, "3", Tool::UpdateStep, theirs).is_err());
    let cards = &app.state.projects[0].cards;
    let mine = cards.iter().find(|c| c.id == card).unwrap();
    assert_eq!(mine.design.steps.len(), 2);
    assert_eq!(
        mine.design.steps[0].state,
        crate::card_design::StepState::Done
    );
    let report = json!({"headline": "All fine"});
    assert!(tool(&mut app, &token, "3c", Tool::SetStatus, report).is_err());
    let status = json!({"text": "  Writing\ntests "});
    tool(&mut app, &token, "4", Tool::SetStatusLine, status).unwrap();
    let long = json!({"text": "x".repeat(500)});
    assert!(tool(&mut app, &token, "5", Tool::SetStatusLine, long).is_err());
    let theirs = json!({"card": other, "text": "mine now"});
    assert!(tool(&mut app, &token, "6", Tool::SetStatusLine, theirs).is_err());
    let cards = &app.state.projects[0].cards;
    let mine = cards.iter().find(|c| c.id == card).unwrap();
    assert_eq!(mine.design.status_line, "Writing tests");
    let clear = json!({"text": ""});
    tool(&mut app, &token, "7", Tool::SetStatusLine, clear).unwrap();
    let cards = &app.state.projects[0].cards;
    let mine = cards.iter().find(|c| c.id == card).unwrap();
    assert!(mine.design.status_line.is_empty());
    // Showing steps is no last word.
    end(&mut app, worker, "");
    assert!(app.state.projects[0].agent(worker).unwrap().silent);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn the_orchestrator_notes_a_decision_and_sets_the_goal_through_tools() {
    let (mut app, folder) = app("brief");
    let (lead, _, _) = team(&mut app);
    let chief = app.state.projects[0].chief().unwrap().id;
    let token = start(&mut app, chief);
    let note = json!({"text": "Use Postgres"});
    tool(&mut app, &token, "1", Tool::NoteDecision, note).unwrap();
    let goal = json!({"text": "A shop app"});
    tool(&mut app, &token, "2", Tool::SetGoal, goal).unwrap();
    let project = &app.state.projects[0];
    assert_eq!(project.decisions.last().unwrap(), "Use Postgres");
    assert_eq!(project.goal, "A shop app");
    // Empty text clears the goal; an empty decision is refused.
    tool(&mut app, &token, "3", Tool::SetGoal, json!({"text": ""})).unwrap();
    assert_eq!(app.state.projects[0].goal, "");
    let empty = json!({"text": " "});
    assert!(tool(&mut app, &token, "4", Tool::NoteDecision, empty).is_err());
    // Only the orchestrator is shown them, and a lead is refused.
    let names = |role: &Role| -> Vec<String> {
        listed(role)
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert!(names(&Role::Chief).contains(&"note_decision".to_owned()));
    assert!(!names(&Role::Lead { repo: 0 }).contains(&"set_goal".to_owned()));
    let token = start(&mut app, lead);
    let why = tool(
        &mut app,
        &token,
        "5",
        Tool::SetGoal,
        json!({"text": "Mine"}),
    )
    .unwrap_err();
    assert!(why.contains("Only the orchestrator"), "{why}");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn many_repeats_in_the_block_are_one_line() {
    let (mut app, folder) = app("repeats");
    let (lead, _, card) = team(&mut app);
    let token = start(&mut app, lead);
    let moved = json!({"card": card, "column": "Checking"});
    tool(&mut app, &token, "1", Tool::MoveCard, moved).unwrap();
    let one = format!("{{\"do\":\"move_card\",\"card\":{card},\"column\":\"Building\"}}");
    let block = format!("```sugento\n[{}]\n```", vec![one; 50].join(","));
    end(&mut app, lead, &block);
    assert_eq!(told(&app, lead, "Left out of your block"), 1);
    assert_eq!(told(&app, lead, "`move_card` (50 times)"), 1);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn set_columns_and_suggest_column_go_through_the_same_checks() {
    let (mut app, folder) = app("columns");
    let (lead, _, _) = team(&mut app);
    let chief = app.state.projects[0].chief().unwrap().id;
    let names = |app: &App| -> Vec<String> {
        let columns = &app.state.projects[0].columns;
        columns.iter().map(|c| c.name.clone()).collect()
    };
    let token = start(&mut app, chief);
    let all = json!({"columns": [
        {"name": "Waiting", "meaning": "Needs you.", "kind": "needs-user"},
        {"name": "Busy", "meaning": "Being built.", "kind": "working"},
        {"name": "Review", "meaning": "Being checked.", "kind": "review"},
        {"name": "Finished", "meaning": "Done.", "kind": "done"},
    ]});
    tool(&mut app, &token, "1", Tool::SetColumns, all).unwrap();
    // The hidden place for merged cards stays after them.
    assert_eq!(names(&app)[..4], ["Waiting", "Busy", "Review", "Finished"]);
    // A set that cannot work is refused with the reason, and nothing changes.
    let bad = json!({"columns": [{"name": "Only", "meaning": "x", "kind": "working"}]});
    let why = tool(&mut app, &token, "2", Tool::SetColumns, bad).unwrap_err();
    assert!(why.contains("set_columns"), "{why}");
    assert_eq!(names(&app).len(), 5);
    // Only a lead suggests.
    let idea = json!({"name": "Design", "meaning": "Being drawn.", "kind": "working", "why": "Designs wait here."});
    let why = tool(&mut app, &token, "3", Tool::SuggestColumn, idea.clone()).unwrap_err();
    assert_eq!(why, "Only team leads suggest columns.");

    let token = start(&mut app, lead);
    tool(&mut app, &token, "1", Tool::SuggestColumn, idea).unwrap();
    assert_eq!(app.state.projects[0].suggested.len(), 1);
    let plain = json!({"name": "Docs", "meaning": "Being written.", "kind": "working"});
    let why = tool(&mut app, &token, "2", Tool::SuggestColumn, plain).unwrap_err();
    assert!(why.contains("why"), "{why}");
    assert_eq!(app.state.projects[0].suggested.len(), 1);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn add_repo_asks_the_user_first_and_only_the_orchestrator_may() {
    let (mut app, folder) = app("add-repo-tool");
    // A project whose repos are real folders, so a new one has a place.
    let (root, mut project) = crate::add_repo::tests::project_in("mcp-repo");
    for agent in &mut project.agents {
        agent.busy = false;
        agent.inbox.clear();
        agent.spec.provider = crate::model::Provider::Claude;
        agent.ready = true;
    }
    project.cards.clear();
    project.queue.clear();
    project
        .agents
        .retain(|a| matches!(a.role, Role::Chief | Role::Lead { .. }));
    project.mode = crate::model::Mode::AskMe;
    app.state.projects = vec![project];
    let lead = app.state.projects[0].lead_of(0).unwrap().id;
    let chief = app.state.projects[0].chief().unwrap().id;
    let repos = app.state.projects[0].repos.len();
    let request = json!({"name": "admin-4711", "why": "For the admin pages."});
    let token = start(&mut app, chief);
    tool(&mut app, &token, "1", Tool::AddRepo, request.clone()).unwrap();
    // Nothing is made before the user says yes.
    let project = &app.state.projects[0];
    assert_eq!(project.repos.len(), repos);
    let agent = project.agent(chief).unwrap();
    assert!(crate::question::pending(agent).is_some());
    let token = start(&mut app, lead);
    let why = tool(&mut app, &token, "1", Tool::AddRepo, request).unwrap_err();
    assert_eq!(why, "Only the orchestrator can add a repo.");
    assert!(!root.join("admin-4711").exists());
    let _ = std::fs::remove_dir_all(folder);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn add_repo_with_github_follows_the_rules_of_the_block() {
    let (mut app, folder) = app("add-repo-github");
    let (root, mut project) = crate::add_repo::tests::project_in("mcp-repo-gh");
    for agent in &mut project.agents {
        agent.busy = false;
        agent.inbox.clear();
        agent.spec.provider = crate::model::Provider::Claude;
        agent.ready = true;
    }
    project.cards.clear();
    project.queue.clear();
    project
        .agents
        .retain(|a| matches!(a.role, Role::Chief | Role::Lead { .. }));
    project.mode = crate::model::Mode::Autopilot;
    app.state.projects = vec![project];
    // No real `gh`: the account cannot be read.
    app.gh = std::sync::Arc::new(|_, _| Err("not logged in".to_owned()));
    let chief = app.state.projects[0].chief().unwrap().id;
    let token = start(&mut app, chief);
    let add = |name: &str, github: &str| json!({"name": name, "github": github});

    // Only `none` or `private`, and a name GitHub accepts.
    let why = tool(&mut app, &token, "1", Tool::AddRepo, add("admin", "public")).unwrap_err();
    assert!(why.contains("`none` or `private`"), "{why}");
    let why = tool(&mut app, &token, "2", Tool::AddRepo, add("-x", "private")).unwrap_err();
    assert!(why.contains("add_repo"), "{why}");
    assert!(!root.join("-x").exists());

    // Past the cap of repos Autopilot may publish without a click, the user
    // is asked instead of the repo being made.
    app.github_auto = crate::add_repo::MAX_AUTO_GITHUB;
    tool(
        &mut app,
        &token,
        "3",
        Tool::AddRepo,
        add("admin", "private"),
    )
    .unwrap();
    assert!(!root.join("admin").exists());
    let _ = std::fs::remove_dir_all(folder);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn with_tools_connected_the_block_does_not_tell_or_finish() {
    let (mut app, folder) = app("block");
    let (lead, worker, card) = team(&mut app);
    let to = name(&app, lead);
    let block = format!(
        "```sugento\n[{{\"do\":\"tell\",\"to\":\"{to}\",\"text\":\"block-4711\"}},{{\"do\":\"done\"}}]\n```"
    );
    start(&mut app, worker);
    end(&mut app, worker, &block);
    assert_eq!(told(&app, lead, "block-4711"), 0);
    assert!(!done(&app, card));
    // It is woken to use the tools, but only once in a row.
    assert!(app.turns.contains_key(&(0, worker)));
    let number = app.turns[&(0, worker)].number;
    let _ = app.on_run(0, worker, number, RunEvent::Tools(true));
    end(&mut app, worker, &block);
    assert!(!app.turns.contains_key(&(0, worker)));
    let agent = app.state.projects[0].agent(worker).unwrap();
    assert!(
        agent
            .transcript
            .iter()
            .any(|e| e.who == Who::System && e.text == crate::NOT_BY_BLOCK)
    );
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn without_a_connection_the_block_works_and_tools_are_refused() {
    let (mut app, folder) = app("down");
    let (lead, worker, _) = team(&mut app);
    let to = name(&app, lead);
    let token = start(&mut app, worker);
    let number = app.turns[&(0, worker)].number;
    let _ = app.on_run(0, worker, number, RunEvent::Tools(false));
    assert!(app.notice.as_ref().unwrap().contains("did not connect"));
    let message = json!({"to": to, "text": "tool-4711"});
    let why = tool(&mut app, &token, "1", Tool::Send, message).unwrap_err();
    assert!(why.contains("not connected"), "{why}");
    let block =
        format!("```sugento\n[{{\"do\":\"tell\",\"to\":\"{to}\",\"text\":\"block-4711\"}}]\n```");
    end(&mut app, worker, &block);
    assert_eq!(told(&app, lead, "block-4711"), 1);
    assert_eq!(told(&app, lead, "tool-4711"), 0);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn general_cannot_take_a_card_threads_report_with_check_mail() {
    let (mut app, folder) = app("thread-mail");
    let chief = app.state.projects[0].chief().unwrap().id;
    let card = app.state.projects[0].cards[0].id;
    let token = start(&mut app, chief);
    let project = &mut app.state.projects[0];
    let report = format!("card #{card}: tests pass");
    project.deliver(chief, "lead:web", &report);
    crate::route_to_card(project, chief, &report);
    project.deliver(chief, "user", "General news");
    let mail = tool(&mut app, &token, "1", Tool::CheckMail, json!({})).unwrap();
    assert_eq!(mail, "[from user] General news");
    let mail = tool(&mut app, &token, "2", Tool::CheckMail, json!({})).unwrap();
    assert_eq!(mail, "No new messages.");
    let inbox = &app.state.projects[0].chief().unwrap().inbox;
    assert_eq!(inbox.len(), 1);
    assert!(inbox[0].contains(&report));
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn check_mail_hands_over_waiting_messages_once() {
    let (mut app, folder) = app("mail");
    let (_, worker, _) = team(&mut app);
    let token = start(&mut app, worker);
    let none = tool(&mut app, &token, "1", Tool::CheckMail, json!({}));
    assert_eq!(none.unwrap(), "No new messages.");
    app.state.projects[0].deliver(worker, "user", "mail-4711");
    // A repeat of the request gets the same answer.
    for _ in 0..2 {
        let read = tool(&mut app, &token, "2", Tool::CheckMail, json!({}));
        assert_eq!(read.unwrap(), "[from user] mail-4711");
    }
    let agent = app.state.projects[0].agent(worker).unwrap();
    assert!(agent.inbox.is_empty());
    assert!(agent.heard_from("user").is_some());
    // A limit gives the message back for the retry.
    let number = app.turns[&(0, worker)].number;
    let error = Some("usage limit reached, resets in 1 hour".to_owned());
    let _ = app.on_run(0, worker, number, RunEvent::Finished { error });
    let agent = app.state.projects[0].agent(worker).unwrap();
    assert!(agent.inbox.iter().any(|m| m.contains("mail-4711")));
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn ask_returns_at_once_and_cannot_flood() {
    let (mut app, folder) = app("ask");
    let (_, worker, _) = team(&mut app);
    let token = start(&mut app, worker);
    let question = json!({"question": "which\u{202E} one?", "options": ["a", "b"]});
    let asked = tool(&mut app, &token, "1", Tool::Ask, question.clone());
    assert!(asked.unwrap().starts_with("Asked."));
    let agent = app.state.projects[0].agent(worker).unwrap();
    let (entry, kept) = crate::question::pending(agent).unwrap();
    assert_eq!(crate::question::text(entry), "which one?");
    assert_eq!(kept.options, ["a", "b"]);
    assert!(agent.needs_user);
    let why = tool(&mut app, &token, "2", Tool::Ask, question).unwrap_err();
    assert!(why.contains("already asked"), "{why}");
    for id in ["3", "4"] {
        let other = json!({"question": id});
        assert!(tool(&mut app, &token, id, Tool::Ask, other).is_ok());
    }
    let why = tool(&mut app, &token, "5", Tool::Ask, json!({"question": "x"})).unwrap_err();
    assert!(why.contains("3 questions"), "{why}");
    let bad = json!({"question": "x", "options": "a"});
    let why = tool(&mut app, &token, "6", Tool::Ask, bad).unwrap_err();
    assert!(why.contains("`options`"), "{why}");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_reused_request_id_with_other_words_is_a_new_message() {
    let (mut app, folder) = app("reused");
    let (lead, worker, _) = team(&mut app);
    let to = name(&app, lead);
    let token = start(&mut app, worker);
    for text in ["first-4711", "second-4711"] {
        let message = json!({"to": to, "text": text});
        assert!(tool(&mut app, &token, "1", Tool::Send, message).is_ok());
        assert_eq!(told(&app, lead, text), 1);
    }
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_block_message_no_tool_sent_is_not_dropped_silently() {
    let (mut app, folder) = app("other");
    let (lead, worker, _) = team(&mut app);
    let to = name(&app, lead);
    let block = |text: &str| {
        format!("```sugento\n[{{\"do\":\"tell\",\"to\":\"{to}\",\"text\":\"{text}\"}}]\n```")
    };
    for (text, woken) in [("same-4711", false), ("other-4711", true)] {
        let token = start(&mut app, worker);
        let message = json!({"to": to, "text": "same-4711"});
        assert!(tool(&mut app, &token, text, Tool::Send, message).is_ok());
        end(&mut app, worker, &block(text));
        assert_eq!(app.turns.contains_key(&(0, worker)), woken, "{text}");
    }
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn send_refuses_a_closed_target_and_a_body_over_the_cap() {
    let (mut app, folder) = app("limits");
    let (lead, worker, card) = team(&mut app);
    let own = name(&app, worker);
    let to = name(&app, lead);
    let token = start(&mut app, worker);
    let message = json!({"to": own, "text": "self-4711"});
    assert!(tool(&mut app, &token, "1", Tool::Send, message).is_err());
    assert_eq!(told(&app, worker, "self-4711"), 0);

    // Large, but under the cap of the door: delivered whole.
    let long = "a".repeat(200_000);
    let message = json!({"to": to, "text": long});
    assert!(tool(&mut app, &token, "2", Tool::Send, message).is_ok());
    assert_eq!(told(&app, lead, &long), 1);

    // Over it, the door refuses the request before the app sees it.
    let other = start(&mut app, lead);
    let cards = &mut app.state.projects[0].cards;
    cards.iter_mut().find(|c| c.id == card).unwrap().closed = true;
    let message = json!({"to": own, "text": "closed-4711"});
    let why = tool(&mut app, &other, "3", Tool::Send, message).unwrap_err();
    assert!(why.contains("folder was removed"), "{why}");

    let (server, listener) = Server::bind(folder.join("door")).unwrap();
    let pass = server.pass(owner(1), Role::Lead { repo: 0 }).unwrap();
    serving(&server, listener);
    let body = rpc(
        "tools/call",
        json!({"name": "send", "arguments": {"to": to, "text": "a".repeat(MAX_BODY)}}),
    );
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n\
         Content-Length: {}\r\n\r\n",
        server.port,
        token_in(&pass.attach().config),
        body.len()
    );
    assert_eq!(send(server.port, &head).0, 413);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn mail_read_in_a_turn_survives_a_failure_a_restart_and_a_stop() {
    let (mut app, folder) = app("keep");
    let (lead, worker, _) = team(&mut app);
    let waiting = |app: &App| {
        let agent = app.state.projects[0].agent(worker).unwrap();
        let lines = agent.inbox.iter().chain(&agent.notes);
        lines.filter(|m| m.contains("kept-4711")).count()
    };
    let read = |app: &mut App| {
        let token = start(app, worker);
        app.state.projects[0].deliver(worker, "user", "kept-4711");
        // Another agent does not see it.
        let other = start(app, lead);
        let theirs = tool(app, &other, "1", Tool::CheckMail, json!({}));
        assert!(!theirs.unwrap().contains("kept-4711"));
        let mine = tool(app, &token, "1", Tool::CheckMail, json!({}));
        assert!(mine.unwrap().contains("kept-4711"));
    };
    read(&mut app);
    let number = app.turns[&(0, worker)].number;
    let error = Some("boom".to_owned());
    let _ = app.on_run(0, worker, number, RunEvent::Finished { error });
    assert_eq!(waiting(&app), 1);

    // Saved with the state, and waiting again after the app restarts.
    let (mut app, other_folder) = self::app("keep-restart");
    team(&mut app);
    read(&mut app);
    let saved = serde_json::to_string(&app.state).unwrap();
    app.state = serde_json::from_str(&saved).unwrap();
    app.turns.clear();
    let _ = app.restart_cut_turns();
    let agent = app.state.projects[0].agent(worker).unwrap();
    let told = agent.reading.iter().chain(&agent.inbox).chain(&agent.notes);
    let sent = agent
        .unsent
        .iter()
        .flat_map(|(notes, mail)| notes.iter().chain(mail));
    assert_eq!(
        told.chain(sent).filter(|m| m.contains("kept-4711")).count(),
        1
    );

    // A turn that ends well is the end of it.
    let (mut app, third) = self::app("keep-done");
    team(&mut app);
    read(&mut app);
    end(&mut app, worker, "ok");
    assert_eq!(waiting(&app), 0);
    let agent = app.state.projects[0].agent(worker).unwrap();
    assert!(agent.reading.is_empty());
    for folder in [folder, other_folder, third] {
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[test]
fn ask_refuses_an_empty_or_endless_question_and_a_stopped_agent() {
    let (mut app, folder) = app("badask");
    let (_, worker, _) = team(&mut app);
    let token = start(&mut app, worker);
    for question in [
        json!({"question": "\u{202E}\u{200B}"}),
        json!({"question": "x".repeat(4001)}),
        json!({"question": "x", "options": vec!["o"; 9]}),
    ] {
        assert!(tool(&mut app, &token, "1", Tool::Ask, question).is_err());
    }
    let project = &mut app.state.projects[0];
    project.agent_mut(worker).unwrap().stopped_by_user = true;
    let why = tool(&mut app, &token, "2", Tool::Ask, json!({"question": "q"})).unwrap_err();
    assert!(why.contains("stopped"), "{why}");
    let agent = app.state.projects[0].agent(worker).unwrap();
    assert!(crate::question::pending(agent).is_none());
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_worker_gets_the_repo_servers_unless_the_project_says_sugento_only() {
    for only in [false, true] {
        let (mut app, folder) = app(if only { "only" } else { "repo" });
        let (_, worker, _) = team(&mut app);
        let repo = folder.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let file = r#"{"mcpServers": {"db": {"command": "x"}}}"#;
        std::fs::write(repo.join(".mcp.json"), file).unwrap();
        let project = &mut app.state.projects[0];
        project.full_access = true;
        project.sugento_tools_only = only;
        project.repos[0].path = repo.clone();
        let _ = start(&mut app, worker);
        assert_eq!(app.mcp_asks.contains_key(&repo), !only);
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// A fake Codex home with files that are not Sugento's, some named like it.
fn fake_home(folder: &Path) -> PathBuf {
    let home = folder.join("fake-codex-home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    for name in [
        "config.toml",
        "auth.json",
        "sessions/one.jsonl",
        "sugento-notes.config.toml",
    ] {
        std::fs::write(home.join(name), format!("users {name}")).unwrap();
    }
    home
}

fn contents(folder: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut found = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        if entry.path().is_dir() {
            found.extend(contents(&entry.path()));
        } else {
            found.insert(entry.path(), std::fs::read(entry.path()).unwrap());
        }
    }
    found
}

#[test]
fn a_codex_turn_leaves_the_users_files_as_they_were() {
    let folder = folder("codex-home");
    let home = fake_home(&folder);
    let before = contents(&home);
    let (mut server, _listener) = Server::bind(folder.join("mcp")).unwrap();
    server.use_codex_home(home.clone());
    let pass = server.pass_codex(owner(1), Role::Chief).unwrap();
    let profile = pass.attach().config;
    private::tests::assert_owner_only(&profile);
    assert_eq!(contents(&home).len(), before.len() + 1);
    drop(pass);
    assert!(!profile.exists());
    assert_eq!(contents(&home), before);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_live_codex_chat_gets_the_same_server_and_token_as_the_profile() {
    let folder = folder("codex-live");
    let home = fake_home(&folder);
    let (mut server, _listener) = Server::bind(folder.join("mcp")).unwrap();
    server.use_codex_home(home.clone());
    let pass = server.pass_codex(owner(1), Role::Chief).unwrap();
    let attach = pass.attach();
    let (key, value) = attach.codex_server().unwrap();
    assert_eq!(key, format!("mcp_servers.{NAME}"));
    let profile = std::fs::read_to_string(&attach.config).unwrap();
    let url = value["url"].as_str().unwrap();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(profile.contains(&format!("url = \"{url}\"")));
    let header = value["http_headers"]["Authorization"].as_str().unwrap();
    assert!(profile.contains(header), "the same token");
    assert_eq!(value["default_tools_approval_mode"], "approve");
    // The file goes with the pass: nothing to read after it.
    drop(pass);
    assert!(attach.codex_server().is_none());
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn only_profiles_of_processes_that_are_gone_are_removed() {
    let folder = folder("codex-pids");
    let home = fake_home(&folder);
    let (mut server, _listener) = Server::bind(folder.join("mcp")).unwrap();
    let ours = server.profiles();
    let sleeper = || {
        let mut command = std::process::Command::new(if cfg!(windows) { "ping" } else { "sleep" });
        if cfg!(windows) {
            command.args(["-n", "60", "127.0.0.1"]);
        } else {
            command.arg("60");
        }
        command.stdout(std::process::Stdio::null()).spawn().unwrap()
    };
    let (mut other, mut gone) = (sleeper(), sleeper());
    gone.kill().unwrap();
    gone.wait().unwrap();
    let file = |pid: u32| home.join(format!("{ours}{pid}-3{PROFILE}"));
    for pid in [other.id(), gone.id(), std::process::id()] {
        std::fs::write(file(pid), "x").unwrap();
    }
    let named_like_ours = home.join(format!("{ours}mine{PROFILE}"));
    std::fs::write(&named_like_ours, "x").unwrap();
    let before = contents(&home);

    server.use_codex_home(home.clone());
    // A second copy of the app keeps its live profile.
    assert!(file(other.id()).exists());
    assert!(!file(gone.id()).exists());
    assert!(!file(std::process::id()).exists());
    assert!(named_like_ours.exists());
    assert_eq!(contents(&home).len(), before.len() - 2);
    other.kill().unwrap();
    other.wait().unwrap();
    let _ = std::fs::remove_dir_all(folder);
}

/// Makes the worker a Codex one and starts a turn of it.
fn start_codex(app: &mut App, id: AgentId) {
    let agent = app.state.projects[0].agent_mut(id).unwrap();
    agent.spec.provider = crate::model::Provider::Codex;
    app.state.projects[0].deliver(id, "user", "go");
    let _ = app.after_change(0);
}

#[test]
fn live_codex_can_list_before_binding_and_call_across_turns() {
    let (mut app, folder) = app("codex-list");
    let (_, worker, _) = team(&mut app);
    app.state.projects[0].live_session = true;
    let home = fake_home(&folder);
    let (mut server, listener) = Server::bind(folder.join("live")).unwrap();
    server.use_codex_home(home);
    serving(&server, listener);
    app.mcp = Some(server);
    start_codex(&mut app, worker);
    let key = (0, worker);
    let live = app.lives[&key].clone();
    let server = app.mcp.as_ref().unwrap();
    let token = lock(&server.tokens)
        .iter()
        .find(|(_, (owner, ..))| owner.agent == worker)
        .unwrap()
        .0
        .clone();
    assert_eq!(stamp_of(&app, &token).turn, IDLE);
    assert_eq!(
        post(server.port, &token.0, &rpc("tools/list", json!({}))).0,
        200
    );
    let role = app.state.projects[0].agent(worker).unwrap().role.clone();
    let rt = crate::session::tests::runtime();
    rt.block_on(async {
        crate::session::tests::open_fake_codex(&live, None).await;
        for prompt in ["first", "second"] {
            let number = app.turns[&key].number;
            let owner = Owner {
                project: 0,
                agent: worker,
                turn: number,
            };
            live.send("slow", true, Some((owner, role.clone())))
                .unwrap();
            let mut events = std::pin::pin!(live.events());
            let event = timeout(Duration::from_secs(120), events.next())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(event, RunEvent::Session(_)));
            let _ = app.on_run(0, worker, number, event);
            assert!(ask(&mut app, &token, json!({})).is_ok(), "{prompt}");
            assert!(app.turns[&key].connected);
            if prompt == "first" {
                assert!(live.interrupt());
                assert!(live.settled().await);
                assert!(ask(&mut app, &token, json!({})).is_err());
                end(&mut app, worker, "ok");
                start_codex(&mut app, worker);
            }
        }
        app.halt_all();
    });
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_stopped_or_killed_codex_turn_takes_its_profile_with_it() {
    for stopped_by_user in [true, false] {
        let (mut app, folder) = app(if stopped_by_user {
            "codex-stop"
        } else {
            "codex-kill"
        });
        let (_, worker, _) = team(&mut app);
        let home = fake_home(&folder);
        let before = contents(&home);
        app.mcp.as_mut().unwrap().use_codex_home(home.clone());
        start_codex(&mut app, worker);
        let pass = app.turns[&(0, worker)].pass.as_ref().unwrap().attach();
        assert!(pass.config.starts_with(&home) && pass.config.exists());
        if stopped_by_user {
            let _ = app.update(Message::Stop(worker));
        } else {
            app.halt_all();
        }
        assert!(!pass.config.exists());
        assert!(app.mcp.as_ref().unwrap().owner(&pass.token).is_none());
        assert_eq!(contents(&home), before);
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[test]
fn without_a_profile_a_codex_turn_uses_the_block_and_says_so_in_the_log() {
    let (mut app, folder) = app("no-profile");
    let (_, worker, _) = team(&mut app);
    let missing = folder.join("no-such-home");
    app.mcp.as_mut().unwrap().use_codex_home(missing.clone());
    start_codex(&mut app, worker);
    let turn = &app.turns[&(0, worker)];
    assert!(turn.pass.is_none());
    let version = turn.instructions.as_deref().unwrap();
    assert!(!version.contains("+tools"), "{version}");
    assert!(!missing.exists());
    // Neither a new session nor one that had the tools is told it has them.
    let project = &app.state.projects[0];
    let mut agent = project.agent(worker).unwrap().clone();
    for primed in [false, true] {
        agent.primed = primed;
        agent.instructions = format!("{}+tools", crate::prompts::version(project, &agent));
        let (text, _) = crate::opening(project, &agent, true, false);
        assert!(!text.contains(crate::prompts::TOOLS), "{text}");
        assert!(text.contains("\"do\":\"tell\""));
        assert!(text.ends_with(crate::NO_TOOLS), "{text}");
    }
    let (with, _) = crate::opening(project, &agent, true, true);
    assert!(!with.contains(crate::NO_TOOLS));
    let log = std::fs::read_to_string(folder.join("calls.log")).unwrap();
    assert!(log.contains("runs without tools"), "{log}");
    let _ = std::fs::remove_dir_all(folder);
}

fn open_pr(app: &mut App, card: u64) {
    let item = app.state.projects[0]
        .cards
        .iter_mut()
        .find(|c| c.id == card)
        .unwrap();
    item.review.running = false;
    item.pr = Some(crate::model::PrInfo {
        number: 7,
        branch: "b".into(),
        state: "OPEN".into(),
        review: String::new(),
        mergeable: "MERGEABLE".into(),
        checks_total: 1,
        checks_passed: 1,
        checks_failed: 0,
    });
}

#[test]
fn a_lead_starts_and_queues_workers_through_tools() {
    let (mut app, folder) = app("spawn-queue");
    let (lead, ..) = team(&mut app);
    let token = start(&mut app, lead);
    let cards = app.state.projects[0].cards.len();
    let spawn = json!({"title": "T", "task": "do it", "issue": 9001});
    assert_eq!(
        tool(&mut app, &token, "1", Tool::Spawn, spawn).unwrap(),
        "Done."
    );
    assert_eq!(app.state.projects[0].cards.len(), cards + 1);
    let queue =
        json!({"title": "Q", "task": "later", "issue": 9002, "after": [9001], "files": ["a.rs"]});
    let queued = app.state.projects[0].queue.len();
    assert_eq!(
        tool(&mut app, &token, "2", Tool::Queue, queue).unwrap(),
        "Done."
    );
    assert_eq!(app.state.projects[0].queue.len(), queued + 1);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn spawn_and_queue_are_refused_when_the_issue_has_a_worker() {
    let (mut app, folder) = app("spawn-taken");
    let (lead, _, card) = team(&mut app);
    let issue = app.state.projects[0]
        .cards
        .iter()
        .find(|c| c.id == card)
        .unwrap()
        .issue
        .unwrap();
    let token = start(&mut app, lead);
    let cards = app.state.projects[0].cards.len();
    let spawn = json!({"title": "T", "task": "x", "issue": issue});
    let why = tool(&mut app, &token, "1", Tool::Spawn, spawn).unwrap_err();
    assert!(why.contains("already works on issue"), "{why}");
    let queue = json!({"title": "T", "task": "x", "issue": issue});
    let why = tool(&mut app, &token, "2", Tool::Queue, queue).unwrap_err();
    assert!(why.contains("already works on issue"), "{why}");
    assert_eq!(app.state.projects[0].cards.len(), cards);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_worker_may_not_use_lead_tools() {
    let (mut app, folder) = app("team-refused");
    let (_, worker, card) = team(&mut app);
    let token = start(&mut app, worker);
    let calls = [
        (
            Tool::Spawn,
            json!({"title": "T", "task": "x"}),
            "start workers",
        ),
        (
            Tool::Queue,
            json!({"title": "T", "task": "x", "issue": 9003}),
            "queue tasks",
        ),
        (
            Tool::RequestReview,
            json!({"card": card}),
            "ask for a review",
        ),
        (
            Tool::SubIssue,
            json!({"parent": 5, "issue": 7}),
            "organise issues",
        ),
        (
            Tool::SetLabels,
            json!({"issue": 7, "labels": ["bug"]}),
            "organise issues",
        ),
    ];
    for (at, (name, arguments, why)) in calls.into_iter().enumerate() {
        let refused = tool(&mut app, &token, &at.to_string(), name, arguments).unwrap_err();
        assert!(refused.contains(why), "{name:?}: {refused}");
    }
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn issue_tools_use_only_the_calling_leads_recorded_repo() {
    let (mut app, folder) = app("issue-tools");
    let (lead, _, _) = team(&mut app);
    let token = start(&mut app, lead);
    app.state.projects[0].repos[0].github = None;
    app.state.projects[0].repos[1].github = Some("other/web".into());
    let labels = json!({"issue": 7, "labels": ["bug"]});
    let why = tool(&mut app, &token, "1", Tool::SetLabels, labels.clone()).unwrap_err();
    assert!(why.contains("no recorded GitHub"), "{why}");
    app.state.projects[0].repos[0].github = Some("octo/web".into());
    let why = tool(
        &mut app,
        &token,
        "2",
        Tool::SubIssue,
        json!({"parent": 5, "issue": 7, "repo": "other/web"}),
    )
    .unwrap_err();
    assert!(why.contains("no argument `repo`"), "{why}");
    // The test harness drops the task before it contacts GitHub.
    let ok = tool(&mut app, &token, "3", Tool::SetLabels, labels).unwrap();
    assert!(ok.contains("sent to GitHub"), "{ok}");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn request_review_looks_at_a_ready_pull_request_and_refuses_the_rest() {
    let (mut app, folder) = app("review");
    let (lead, worker, card) = team(&mut app);
    let token = start(&mut app, lead);
    let ask = json!({"card": card});
    // The worker's turn is over and it is idle; the pull request is green.
    open_pr(&mut app, card);
    assert_eq!(
        tool(&mut app, &token, "1", Tool::RequestReview, ask.clone()).unwrap(),
        "Done."
    );
    // A look really started, and a second call at once waits.
    assert!(app.reviews.looking.contains_key(&(0, card)));
    let why = tool(&mut app, &token, "1b", Tool::RequestReview, ask.clone()).unwrap_err();
    assert!(why.contains("try again in"), "{why}");
    app.reviews.looked_at.clear();
    // A review that runs already is not asked for twice.
    app.state.projects[0]
        .cards
        .iter_mut()
        .find(|c| c.id == card)
        .unwrap()
        .review
        .running = true;
    let why = tool(&mut app, &token, "2", Tool::RequestReview, ask.clone()).unwrap_err();
    assert!(why.contains("reviewed already"), "{why}");
    // A user's stop wins: no review is asked for a stopped worker.
    open_pr(&mut app, card);
    app.state.projects[0]
        .agent_mut(worker)
        .unwrap()
        .stopped_by_user = true;
    let why = tool(&mut app, &token, "3", Tool::RequestReview, ask).unwrap_err();
    assert!(why.contains("user stopped"), "{why}");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn request_review_refuses_another_repo_no_pr_and_the_demo() {
    let (mut app, folder) = app("review-refused");
    let (lead, _, card) = team(&mut app);
    let token = start(&mut app, lead);
    let other = app.state.projects[0]
        .cards
        .iter()
        .find(|c| c.repo != 0)
        .unwrap()
        .id;
    let why = tool(
        &mut app,
        &token,
        "1",
        Tool::RequestReview,
        json!({"card": other}),
    )
    .unwrap_err();
    assert!(why.contains("belongs to another repo"), "{why}");
    app.state.projects[0]
        .cards
        .iter_mut()
        .find(|c| c.id == card)
        .unwrap()
        .pr = None;
    let why = tool(
        &mut app,
        &token,
        "2",
        Tool::RequestReview,
        json!({"card": card}),
    )
    .unwrap_err();
    assert!(why.contains("no pull request"), "{why}");
    open_pr(&mut app, card);
    // The demo has no GitHub (and its window passes no tool calls at all).
    app.demo = true;
    let why = app.request_review(0, lead, card).unwrap_err();
    assert!(why.contains("demo"), "{why}");
    assert!(app.reviews.looking.is_empty());
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn progress_note_emoji_and_accent_by_tool_follow_the_same_checks() {
    let (mut app, folder) = app("design-look");
    let (_lead, worker, card) = team(&mut app);
    let other = app.state.projects[0]
        .cards
        .iter()
        .find(|c| c.id != card)
        .unwrap()
        .id;
    let token = start(&mut app, worker);
    tool(
        &mut app,
        &token,
        "1",
        Tool::SetProgress,
        json!({"percent": 40}),
    )
    .unwrap();
    tool(
        &mut app,
        &token,
        "2",
        Tool::SetNote,
        json!({"text": "On it"}),
    )
    .unwrap();
    tool(
        &mut app,
        &token,
        "3",
        Tool::SetEmoji,
        json!({"emoji": "🔧"}),
    )
    .unwrap();
    tool(
        &mut app,
        &token,
        "4",
        Tool::SetAccent,
        json!({"accent": "violet"}),
    )
    .unwrap();
    for (id, tool_, args) in [
        ("5", Tool::SetProgress, json!({"percent": 101})),
        ("5a", Tool::SetProgress, json!({"percent": -3})),
        ("5b", Tool::SetProgress, json!({"percent": 50.5})),
        ("5c", Tool::SetProgress, json!({"percent": "50"})),
        ("6", Tool::SetEmoji, json!({"emoji": "ab"})),
        ("7", Tool::SetAccent, json!({"accent": "#ff0000"})),
        ("7a", Tool::SetAccent, json!({"accent": "red"})),
        ("8", Tool::SetNote, json!({"text": "w ".repeat(41)})),
        // A mistyped key is refused and names the right one; it never clears.
        ("8a", Tool::SetProgress, json!({"progress": 10})),
        ("8b", Tool::SetProgress, json!({})),
        ("8c", Tool::SetAccent, json!({"colour": "blue"})),
        ("8d", Tool::SetNote, json!({"note": "x"})),
        ("8e", Tool::SetEmoji, json!({"text": "🔧"})),
    ] {
        assert!(tool(&mut app, &token, id, tool_, args).is_err(), "{id}");
    }
    let why = tool(
        &mut app,
        &token,
        "8f",
        Tool::SetProgress,
        json!({"progress": 10}),
    )
    .unwrap_err();
    assert!(why.contains("percent"), "{why}");
    let why = tool(
        &mut app,
        &token,
        "8g",
        Tool::SetAccent,
        json!({"accent": "red"}),
    )
    .unwrap_err();
    assert!(
        why.contains("blue, violet, pink, teal, grey, brown"),
        "{why}"
    );
    let still = app.state.projects[0]
        .cards
        .iter()
        .find(|c| c.id == card)
        .unwrap();
    assert_eq!(
        (still.design.progress, still.design.note.as_str()),
        (Some(40), "On it")
    );
    for (id, tool_, args) in [
        ("9", Tool::SetProgress, json!({"card": other, "percent": 1})),
        ("10", Tool::SetNote, json!({"card": other, "text": "x"})),
        ("11", Tool::SetEmoji, json!({"card": other, "emoji": "🔧"})),
        (
            "12",
            Tool::SetAccent,
            json!({"card": other, "accent": "red"}),
        ),
    ] {
        let why = tool(&mut app, &token, id, tool_, args).unwrap_err();
        assert!(why.contains("own card"), "{why}");
    }
    let mine = app.state.projects[0]
        .cards
        .iter()
        .find(|c| c.id == card)
        .unwrap()
        .design
        .clone();
    assert_eq!(mine.progress, Some(40));
    assert_eq!(mine.note, "On it");
    assert_eq!(mine.emoji, "🔧");
    assert_eq!(mine.accent, Some(crate::card_design::Accent::Violet));
    // An explicit null or empty text clears a part.
    tool(
        &mut app,
        &token,
        "13",
        Tool::SetProgress,
        json!({"percent": null}),
    )
    .unwrap();
    tool(
        &mut app,
        &token,
        "14",
        Tool::SetAccent,
        json!({"accent": null}),
    )
    .unwrap();
    tool(&mut app, &token, "15", Tool::SetNote, json!({"text": ""})).unwrap();
    tool(&mut app, &token, "16", Tool::SetEmoji, json!({"emoji": ""})).unwrap();
    let mine = app.state.projects[0]
        .cards
        .iter()
        .find(|c| c.id == card)
        .unwrap();
    assert_eq!(mine.design, crate::card_design::Design::default());
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn badges_fields_and_links_by_tool_follow_the_same_checks() {
    let (mut app, folder) = app("design-parts");
    let (lead, worker, card) = team(&mut app);
    let other = app.state.projects[0]
        .cards
        .iter()
        .find(|c| c.id != card)
        .unwrap()
        .id;
    let token = start(&mut app, worker);
    let badges = json!({"badges": [{"text": "Tests pass", "tone": "good"}, {"text": "x"}]});
    tool(&mut app, &token, "1", Tool::SetBadges, badges).unwrap();
    let fields = json!({"fields": [{"label": "Branch", "value": "main"}]});
    tool(&mut app, &token, "2", Tool::SetFields, fields.clone()).unwrap();
    let ok = json!({"links": [{"label": "PR", "url": "https://example.com/pr/1"}]});
    tool(&mut app, &token, "3", Tool::SetLinks, ok).unwrap();
    // A bad address, too many badges and another worker's card are refused.
    let bad = json!({"links": [{"label": "PR", "url": "https://example.com/?a=1\"x"}]});
    assert!(tool(&mut app, &token, "4", Tool::SetLinks, bad).is_err());
    let six =
        json!({"badges": (0..5).map(|i| json!({"text": format!("b{i}")})).collect::<Vec<_>>()});
    assert!(tool(&mut app, &token, "5", Tool::SetBadges, six).is_err());
    for (id, tool_, args) in [
        ("6", Tool::SetFields, json!({"card": other, "fields": []})),
        ("7", Tool::SetBadges, json!({"card": other, "badges": []})),
        ("8", Tool::SetLinks, json!({"card": other, "links": []})),
    ] {
        let why = tool(&mut app, &token, id, tool_, args).unwrap_err();
        assert!(why.contains("own card"), "{why}");
    }
    let design = |app: &App, id: u64| {
        app.state.projects[0]
            .cards
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .design
            .clone()
    };
    let mine = design(&app, card);
    assert_eq!(
        (mine.badges.len(), mine.fields.len(), mine.links.len()),
        (2, 1, 1)
    );
    assert!(design(&app, other).badges.is_empty());
    // A lead of the repo may change a card of its repo; an unknown card is a clear error.
    let token = start(&mut app, lead);
    tool(
        &mut app,
        &token,
        "1",
        Tool::SetFields,
        json!({"card": card, "fields": []}),
    )
    .unwrap();
    let why = tool(
        &mut app,
        &token,
        "2",
        Tool::SetFields,
        json!({"card": 99999, "fields": []}),
    )
    .unwrap_err();
    assert!(why.contains("no card"), "{why}");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn between_turns_the_door_lists_tools_but_refuses_every_call() {
    let folder = folder("idle");
    let (server, listener) = Server::bind(folder.clone()).unwrap();
    serving(&server, listener);
    let port = server.port;
    let role = Role::Lead { repo: 0 };
    let pass = server.pass(owner(1), role.clone()).unwrap();
    let token = token_in(&pass.attach().config);
    let call = rpc("tools/call", json!({"name": "whoami", "arguments": {}}));
    // Bound: the call reaches the app (the served handler names the tool).
    let (_, reply) = post(port, &token, &call);
    assert_eq!(reply["result"]["content"][0]["text"], "whoami");

    pass.unbind();
    // Between turns the tool's own reconnect still works...
    let init = rpc("initialize", json!({"protocolVersion": "2025-03-26"}));
    assert_eq!(post(port, &token, &init).0, 200);
    let (status, reply) = post(port, &token, &rpc("ping", json!({})));
    assert_eq!((status, reply["result"].is_object()), (200, true));
    let (status, reply) = post(port, &token, &rpc("tools/list", json!({})));
    assert_eq!(status, 200);
    assert!(!reply["result"]["tools"].as_array().unwrap().is_empty());
    // ...and only the call that acts is refused, before it reaches the app.
    let (status, reply) = post(port, &token, &call);
    assert_eq!(status, 200);
    assert_eq!(reply["result"]["isError"], true);
    assert!(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("over")
    );

    // The next turn binds it again.
    pass.bind(owner(2), role);
    let (_, reply) = post(port, &token, &call);
    assert_eq!(reply["result"]["content"][0]["text"], "whoami");
    drop(pass);
    // Revoked: nothing at all.
    assert_eq!(post(port, &token, &init).0, 401);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_call_taken_in_by_an_earlier_turn_is_refused_in_a_later_one() {
    let (mut app, folder) = app("stamp");
    let chief = app.state.projects[0].chief().unwrap().id;
    let token = start(&mut app, chief);
    let current = app.mcp.as_ref().unwrap().owner(&token).unwrap();
    let mut call = |stamp: Owner| {
        let (call, mut answer) = Call::new(
            token.clone(),
            "1".to_owned(),
            Tool::Whoami,
            json!({}),
            stamp,
        );
        let _ = app.update(Message::Mcp(call));
        answer.try_recv().unwrap().expect("an answer")
    };
    // Stamped with the owner it has now: carried out.
    assert!(call(current).is_ok());
    // Stamped by an earlier turn of the same process: refused.
    let earlier = Owner {
        turn: current.turn - 1,
        ..current
    };
    let why = call(earlier).unwrap_err();
    assert!(why.contains("over"), "{why}");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_turn_that_starts_without_the_server_closes_the_live_process_after_it() {
    let (mut app, folder) = app("retire");
    let worker = team(&mut app).1;
    start(&mut app, worker);
    let live = crate::session::Live::new(&crate::runner::TurnRequest {
        provider: crate::model::Provider::Claude,
        model: "haiku".to_owned(),
        effort: String::new(),
        cwd: std::env::temp_dir(),
        session: None,
        prompt: String::new(),
        full_access: false,
        mcp: None,
        plugins: Vec::new(),
    });
    app.lives.insert((0, worker), live.clone());
    let number = app.turns[&(0, worker)].number;
    let _ = app.on_run(0, worker, number, RunEvent::Tools(false));
    // Still open while the turn runs.
    assert!(app.lives.contains_key(&(0, worker)));
    let _ = app.on_run(0, worker, number, RunEvent::Finished { error: None });
    assert!(!app.lives.contains_key(&(0, worker)));
    assert!(live.is_over());
    // Not a Stop: no mark on the agent.
    assert!(!app.state.projects[0].agent(worker).unwrap().stopped_by_user);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_failure_to_connect_moves_the_agent_to_the_usual_runner_with_one_log_line() {
    let (mut app, folder) = app("twice");
    app.state.projects[0].live_session = true;
    let worker = team(&mut app).1;
    for round in 1..=2 {
        // Like `start`, but the tool says "not connected" by itself.
        app.state.projects[0].deliver(worker, "user", "go");
        let _ = app.after_change(0);
        let number = app.turns[&(0, worker)].number;
        if round == 1 {
            assert!(app.lives.contains_key(&(0, worker)));
            let _ = app.on_run(0, worker, number, RunEvent::Tools(false));
        } else {
            // One process per message for this agent from now on.
            assert!(!app.lives.contains_key(&(0, worker)));
            let turn = &app.turns[&(0, worker)];
            assert!(!turn.tools);
            assert!(turn.prompt.contains("\"do\":\"tell\""));
            assert!(turn.prompt.contains("\"failed:\""));
            assert!(!turn.prompt.contains(crate::prompts::TOOLS));
        }
        let _ = app.on_run(0, worker, number, RunEvent::Finished { error: None });
    }
    assert_eq!(app.live_lines.len(), 1);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_call_accepted_in_one_turn_and_read_in_the_next_is_refused() {
    let folder = folder("late");
    let (server, listener) = Server::bind(folder.clone()).unwrap();
    serving(&server, listener);
    let port = server.port;
    let role = Role::Lead { repo: 0 };
    let pass = server.pass(owner(1), role.clone()).unwrap();
    let token = token_in(&pass.attach().config);
    let call = rpc("tools/call", json!({"name": "whoami", "arguments": {}}));
    // Turn 1: the connection is open and the head is sent, the body is held
    // back, so the server has accepted it but not read the call.
    let mut late = Client::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {}\r\n\r\n",
        call.len()
    );
    late.write_all(head.as_bytes()).unwrap();
    // The accept loop is in order: once this answers, `late` was accepted.
    let ping = rpc("ping", json!({}));
    assert_eq!(post(port, &token, &ping).0, 200);
    // The turn is interrupted and the next one is bound.
    pass.unbind();
    pass.bind(owner(2), role);
    late.write_all(call.as_bytes()).unwrap();
    let mut reply = String::new();
    late.read_to_string(&mut reply).unwrap();
    let (_, body) = reply.split_once("\r\n\r\n").unwrap();
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["result"]["isError"], true);
    assert!(
        body["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("over")
    );
    // A call of turn 2 still works, and nothing is stuck.
    let (_, reply) = post(port, &token, &call);
    assert_eq!(reply["result"]["content"][0]["text"], "whoami");
    drop(pass);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_call_from_a_connection_older_than_the_last_bind_is_refused_when_carried_out() {
    let (mut app, folder) = app("accepted");
    let chief = app.state.projects[0].chief().unwrap().id;
    let token = start(&mut app, chief);
    let stamp = stamp_of(&app, &token);
    let mut run = |accepted: u64| {
        let (mut call, mut answer) = Call::new(
            token.clone(),
            "1".to_owned(),
            Tool::Whoami,
            json!({}),
            stamp,
        );
        call.accepted = Some(accepted);
        let _ = app.update(Message::Mcp(call));
        answer.try_recv().unwrap().expect("an answer")
    };
    // Accepted before the token was bound for this turn: refused.
    let why = run(0).unwrap_err();
    assert!(why.contains("over"), "{why}");
    // Accepted after the latest change: carried out.
    assert!(run(u64::MAX).is_ok());
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_request_waiting_in_the_backlog_when_the_next_turn_binds_is_refused() {
    let folder = folder("backlog");
    let (server, listener) = Server::bind(folder.clone()).unwrap();
    let port = server.port;
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let stream = server.serve(listener);
    // The handler blocks its thread, so the accept loop cannot run: whatever
    // connects now waits in the backlog.
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(stream.for_each(async |call| {
                let _ = entered_tx.send(());
                let _ = released.recv();
                if let Some(reply) = call.take_reply() {
                    let _ = reply.send(Ok(call.tool.name().to_owned()));
                }
            }));
    });
    let role = Role::Lead { repo: 0 };
    let pass = server.pass(owner(1), role.clone()).unwrap();
    let token = token_in(&pass.attach().config);
    let call = rpc("tools/call", json!({"name": "whoami", "arguments": {}}));
    // Without a started server there is nothing to empty yet; the first
    // call starts the loop, then holds it.
    let first = {
        let (token, call) = (token.clone(), call.clone());
        std::thread::spawn(move || post(port, &token, &call))
    };
    entered.recv().unwrap();
    // Turn 1's late request: complete, sent, not yet accepted.
    let mut late = Client::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {}\r\n\r\n{call}",
        call.len()
    );
    late.write_all(request.as_bytes()).unwrap();
    // Turn 2 starts: the waiting connection is stamped as turn 1's.
    pass.unbind();
    pass.bind(owner(2), role);
    release.send(()).unwrap();
    release.send(()).unwrap();
    let mut reply = String::new();
    late.read_to_string(&mut reply).unwrap();
    let (_, body) = reply.split_once("\r\n\r\n").unwrap();
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["result"]["isError"], true, "{body}");
    assert!(
        body["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("over")
    );
    assert_eq!(first.join().unwrap().0, 200);
    // A call made in turn 2 works.
    let (_, reply) = post(port, &token, &call);
    assert_eq!(reply["result"]["content"][0]["text"], "whoami");
    drop(pass);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_flood_in_the_backlog_does_not_hold_bind_longer_than_the_limit() {
    let folder = folder("flood");
    let (server, listener) = Server::bind(folder.clone()).unwrap();
    let port = server.port;
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let stream = server.serve(listener);
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(stream.for_each(async |call| {
                let _ = entered_tx.send(());
                let _ = released.recv();
                if let Some(reply) = call.take_reply() {
                    let _ = reply.send(Ok(call.tool.name().to_owned()));
                }
            }));
    });
    let role = Role::Lead { repo: 0 };
    let pass = server.pass(owner(1), role.clone()).unwrap();
    let token = token_in(&pass.attach().config);
    let call = rpc("tools/call", json!({"name": "whoami", "arguments": {}}));
    let first = {
        let (token, call) = (token.clone(), call.clone());
        std::thread::spawn(move || post(port, &token, &call))
    };
    entered.recv().unwrap();
    // Many waiting connections.
    const FLOOD: usize = 40;
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {}\r\n\r\n{call}",
        call.len()
    );
    let mut waiting: Vec<Client> = (0..FLOOD)
        .map(|_| {
            let mut client = Client::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            client.write_all(request.as_bytes()).unwrap();
            client
        })
        .collect();
    pass.unbind();
    // Takes in what waits, and never longer than the limit.
    let began = std::time::Instant::now();
    pass.bind(owner(2), role);
    assert!(began.elapsed() < DRAIN_LIMIT + Duration::from_secs(60));
    // One for each, in case the limit leaves some to the normal loop.
    for _ in 0..=FLOOD {
        release.send(()).unwrap();
    }
    let mut seen = Vec::new();
    for client in &mut waiting {
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        let (_, body) = reply.split_once("\r\n\r\n").unwrap();
        let body: Value = serde_json::from_str(body).unwrap();
        seen.push(body["result"]["isError"].as_bool().unwrap());
    }
    // All of them were taken in within the limit, as turn 1's: all refused.
    assert_eq!(seen.len(), FLOOD);
    assert!(seen.iter().all(|refused| *refused), "{seen:?}");
    assert_eq!(first.join().unwrap().0, 200);
    drop(pass);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_flood_of_connections_beyond_the_backlog_cannot_carry_a_late_call_into_the_next_turn() {
    let folder = folder("backlogflood");
    let (server, listener) = Server::bind(folder.clone()).unwrap();
    let port = server.port;
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let stream = server.serve(listener);
    // The handler blocks the runtime's thread: only the accept thread of its
    // own can take connections in now.
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(stream.for_each(async |call| {
                let _ = entered_tx.send(());
                let _ = released.recv();
                if let Some(reply) = call.take_reply() {
                    let _ = reply.send(Ok(call.tool.name().to_owned()));
                }
            }));
    });
    let role = Role::Lead { repo: 0 };
    let pass = server.pass(owner(1), role.clone()).unwrap();
    let token = token_in(&pass.attach().config);
    let call = rpc("tools/call", json!({"name": "whoami", "arguments": {}}));
    let first = {
        let (token, call) = (token.clone(), call.clone());
        std::thread::spawn(move || post(port, &token, &call))
    };
    entered.recv().unwrap();
    // Turn 1's late calls: far more connections than any backlog holds.
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {}\r\n\r\n{call}",
        call.len()
    );
    // A refused connect (a full backlog on a loaded machine) is a call that
    // never got in: it is skipped.
    let mut late: Vec<Client> = (0..1500)
        .filter_map(|_| {
            let mut client = Client::connect((Ipv4Addr::LOCALHOST, port)).ok()?;
            client.write_all(request.as_bytes()).ok()?;
            Some(client)
        })
        .collect();
    pass.unbind();
    pass.bind(owner(2), role);
    // One release frees the runtime for the first call; one is kept for the
    // new turn's call.
    release.send(()).unwrap();
    release.send(()).unwrap();
    first.join().unwrap();
    // Every late call was refused or dropped; none was carried out.
    let mut refused = 0;
    for client in &mut late {
        let mut reply = String::new();
        let _ = client.read_to_string(&mut reply);
        if let Some((_, body)) = reply.split_once("\r\n\r\n") {
            let body: Value = serde_json::from_str(body).unwrap();
            assert_eq!(body["result"]["isError"], true, "{body}");
            refused += 1;
        }
    }
    assert!(refused > 0);
    // The new turn's call works.
    let (_, reply) = post(port, &token, &call);
    assert_eq!(reply["result"]["content"][0]["text"], "whoami");
    drop(pass);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_connection_taken_in_just_before_a_bind_is_not_stamped_after_it() {
    let folder = folder("gap");
    let (server, listener) = Server::bind(folder.clone()).unwrap();
    serving(&server, listener);
    let port = server.port;
    let role = Role::Lead { repo: 0 };
    let pass = server.pass(owner(1), role.clone()).unwrap();
    let token = token_in(&pass.attach().config);
    let call = rpc("tools/call", json!({"name": "whoami", "arguments": {}}));
    assert_eq!(post(port, &token, &rpc("ping", json!({}))).0, 200);
    // Holding the marks stops the accept thread right after it took a
    // connection out of the kernel and before it stamped it: the gap.
    let hold = server.marks.pending.lock().unwrap();
    let before = server.marks.accepted.load(Ordering::SeqCst);
    let mut late = Client::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {}\r\n\r\n{call}",
        call.len()
    );
    late.write_all(request.as_bytes()).unwrap();
    while server.marks.accepted.load(Ordering::SeqCst) == before {
        std::thread::yield_now();
    }
    std::thread::scope(|scope| {
        // The next turn binds inside the gap.
        scope.spawn(|| {
            pass.unbind();
            pass.bind(owner(2), role.clone());
        });
        // The change holds the tokens while it waits to mark the door.
        while server.tokens.try_lock().is_ok() {
            std::thread::yield_now();
        }
        drop(hold);
    });
    let mut reply = String::new();
    late.read_to_string(&mut reply).unwrap();
    let (_, body) = reply.split_once("\r\n\r\n").unwrap();
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["result"]["isError"], true, "{body}");
    // A call of turn 2 works.
    let (_, reply) = post(port, &token, &call);
    assert_eq!(reply["result"]["content"][0]["text"], "whoami");
    drop(pass);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_change_the_full_door_refuses_to_mark_is_marked_once_there_is_room() {
    // A port bound but not listening refuses every mark, like a full door.
    // The socket stays bound for the whole test, so no other test gets the
    // port; it starts to listen when the door has room again.
    let holder = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    holder
        .bind(&std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into())
        .unwrap();
    let address = holder.local_addr().unwrap().as_socket().unwrap();
    let marks = Arc::new(Marks::default());
    let began = std::time::Instant::now();
    assert!(!write_mark(&marks, address, 42, Duration::from_millis(30)));
    assert!(began.elapsed() < Duration::from_secs(60));
    // Nothing counts as marked: until the mark is in, what the door takes in
    // keeps the count before the change, so an old call is refused.
    assert_eq!(marks.marked.load(Ordering::SeqCst), 0);
    assert!(marks.pending.lock().unwrap().is_empty());
    let later = {
        let marks = marks.clone();
        std::thread::spawn(move || mark_later(&marks, address, 42))
    };
    std::thread::sleep(Duration::from_millis(100));
    assert!(marks.pending.lock().unwrap().is_empty());
    // Room again: the owed mark goes in.
    holder.listen(8).unwrap();
    later.join().unwrap();
    assert_eq!(marks.marked.load(Ordering::SeqCst), 42);
    let pending = marks.pending.lock().unwrap();
    assert_eq!(
        pending
            .values()
            .map(|(count, _)| *count)
            .collect::<Vec<_>>(),
        [42]
    );
    drop(pending);
    // A mark owed for an earlier change is not written once a later one is.
    let began = std::time::Instant::now();
    mark_later(&marks, address, 7);
    assert!(began.elapsed() < Duration::from_secs(60));
    assert_eq!(marks.pending.lock().unwrap().len(), 1);
    // A stopped server gives an owed mark up.
    let closed = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    closed
        .bind(&std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into())
        .unwrap();
    let closed = closed.local_addr().unwrap().as_socket().unwrap();
    marks.stopped.store(true, Ordering::SeqCst);
    mark_later(&marks, closed, 99);
    assert_eq!(marks.marked.load(Ordering::SeqCst), 42);
    drop(holder);
}

/// How many connections the flood opens: 1500, or a quarter of what the
/// process may hold open when that is less.
fn flood_size() -> usize {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` is a valid, writable `rlimit`.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
            let room = usize::try_from(limit.rlim_cur / 4).unwrap_or(usize::MAX);
            return room.clamp(32, 1500);
        }
    }
    1500
}

#[test]
fn a_late_call_of_an_ended_turn_is_refused_after_a_flood_beyond_the_backlog() {
    let folder = folder("retired");
    let (server, listener) = Server::bind(folder.clone()).unwrap();
    let port = server.port;
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let stream = server.serve(listener);
    // The handler blocks the runtime's thread: only the accept thread of its
    // own takes connections in.
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(stream.for_each(async |call| {
                let _ = entered_tx.send(());
                let _ = released.recv();
                if let Some(reply) = call.take_reply() {
                    let _ = reply.send(Ok(call.tool.name().to_owned()));
                }
            }));
    });
    let role = Role::Lead { repo: 0 };
    let first = server.pass(owner(1), role.clone()).unwrap();
    let old = token_in(&first.attach().config);
    let call = rpc("tools/call", json!({"name": "whoami", "arguments": {}}));
    let held = {
        let (old, call) = (old.clone(), call.clone());
        std::thread::spawn(move || post(port, &old, &call))
    };
    entered.recv().unwrap();
    // Turn 1's late calls: far more connections than any backlog holds.
    let with = |token: &str| {
        format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
             Content-Length: {}\r\n\r\n{call}",
            call.len()
        )
    };
    // Every client holds a descriptor until the end, and a CI runner may allow
    // few (macOS: 256): the flood is a fraction of the limit, so the test and
    // the ones running beside it never run out. A connect that gets no room
    // gives up quickly, as the door's refusal is what is being tested.
    let flood: Vec<Client> = (0..flood_size())
        .filter_map(|_| {
            let address: std::net::SocketAddr = (Ipv4Addr::LOCALHOST, port).into();
            let mut client = Client::connect_timeout(&address, Duration::from_millis(200)).ok()?;
            client.write_all(with(&old).as_bytes()).ok()?;
            Some(client)
        })
        .collect();
    // Turn 1 ends and turn 2 starts with a token of its own.
    drop(first);
    let second = server.pass(owner(2), role).unwrap();
    let new = token_in(&second.attach().config);
    release.send(()).unwrap();
    release.send(()).unwrap();
    held.join().unwrap();
    // Every call of the flood was refused or dropped; none was carried out.
    let mut refused = 0;
    for mut client in flood {
        let mut reply = String::new();
        let _ = client.read_to_string(&mut reply);
        if let Some((_, body)) = reply.split_once("\r\n\r\n") {
            let body: Value = serde_json::from_str(body).unwrap();
            assert_eq!(body["result"]["isError"], true, "{body}");
            refused += 1;
        }
    }
    assert!(refused > 0);
    // A call of turn 1 that never got into the full backlog and is tried
    // again now: taken in long after the change, it still carries turn 1's
    // token, so it is refused with a plain answer.
    let mut late = Client::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    late.write_all(with(&old).as_bytes()).unwrap();
    let mut reply = String::new();
    late.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["result"]["isError"], true, "{body}");
    assert_eq!(body["result"]["content"][0]["text"], OVER);
    // Turn 2's own call works.
    let (_, reply) = post(port, &new, &call);
    assert_eq!(reply["result"]["content"][0]["text"], "whoami");
    drop(second);
    let _ = std::fs::remove_dir_all(folder);
}
