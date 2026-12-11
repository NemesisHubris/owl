//! The server end to end, as a client sees it, with the offline mock provider.

use std::time::Duration;

use clap::Parser;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

use super::*;

struct Client {
    to: tokio::io::WriteHalf<DuplexStream>,
    from: Lines<BufReader<tokio::io::ReadHalf<DuplexStream>>>,
    next_id: u64,
    server: JoinHandle<Result<()>>,
    /// Sessions, keys and images go here rather than in the real `~/.lumo`, while this holds
    /// the environment.
    _home: lumo_tools::testing::TestHome,
}

impl Client {
    fn start(args: &[&str]) -> Self {
        let home = lumo_tools::testing::test_home();
        let mut argv = vec!["lumo", "--provider", "mock"];
        argv.extend(args);
        argv.push("acp");
        let cli = Cli::try_parse_from(argv).unwrap();
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let (their_in, their_out) = tokio::io::split(theirs);
        let server = tokio::spawn(serve(cli, std::env::temp_dir(), their_in, their_out));
        let (from, to) = tokio::io::split(ours);
        Self {
            to,
            from: BufReader::new(from).lines(),
            next_id: 100,
            server,
            _home: home,
        }
    }

    async fn send(&mut self, v: Value) {
        self.to
            .write_all(format!("{v}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn ask(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(20), self.from.next_line())
            .await
            .expect("the agent went quiet")
            .unwrap()
            .expect("the agent hung up");
        serde_json::from_str(&line).unwrap()
    }

    /// The answer to request `id`, and the notifications that came before it.
    async fn answer(&mut self, id: u64) -> (Value, Vec<Value>) {
        let mut before = vec![];
        loop {
            let m = self.next().await;
            if m["id"] == id && m.get("method").is_none() {
                return (m, before);
            }
            before.push(m);
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> (Value, Vec<Value>) {
        let id = self.ask(method, params).await;
        self.answer(id).await
    }

    async fn new_session(&mut self, cwd: &Path) -> String {
        let (init, _) = self
            .call(
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
            )
            .await;
        assert_eq!(init["result"]["protocolVersion"], 1);
        let (new, _) = self
            .call("session/new", json!({"cwd": cwd, "mcpServers": []}))
            .await;
        let id = new["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{new}"))
            .to_string();
        // The slash commands follow the answer.
        let commands = self.next().await;
        assert_eq!(
            commands["params"]["update"]["sessionUpdate"],
            "available_commands_update"
        );
        id
    }

    async fn hang_up(mut self) {
        self.to.shutdown().await.unwrap();
        tokio::time::timeout(Duration::from_secs(20), self.server)
            .await
            .expect("the agent didn't stop")
            .unwrap()
            .unwrap();
    }
}

fn updates(msgs: &[Value], kind: &str) -> Vec<Value> {
    msgs.iter()
        .filter(|m| m["method"] == "session/update")
        .map(|m| m["params"]["update"].clone())
        .filter(|u| u["sessionUpdate"] == kind)
        .collect()
}

fn said(msgs: &[Value], kind: &str) -> String {
    updates(msgs, kind)
        .iter()
        .filter_map(|u| u["content"]["text"].as_str())
        .collect()
}

fn workspace() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn initialize_says_what_the_agent_can_do() {
    let mut c = Client::start(&[]);
    let (init, _) = c
        .call(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        )
        .await;
    let r = &init["result"];
    assert_eq!(r["agentInfo"]["name"], "lumo-code");
    assert_eq!(r["agentCapabilities"]["loadSession"], true);
    assert_eq!(r["agentCapabilities"]["promptCapabilities"]["image"], true);
    assert_eq!(
        r["agentCapabilities"]["sessionCapabilities"]["list"],
        json!({})
    );
    assert_eq!(r["authMethods"][0]["id"], LOGIN_METHOD);
    let (unknown, _) = c.call("nope/nothing", json!({})).await;
    assert_eq!(unknown["error"]["code"], RpcError::METHOD_NOT_FOUND);
    let (missing, _) = c
        .call("session/prompt", json!({"sessionId": "nope", "prompt": []}))
        .await;
    assert_eq!(missing["error"]["code"], RpcError::NOT_FOUND);
    assert_eq!(missing["error"]["data"]["sessionId"], "nope");
    c.hang_up().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_streams_the_reply_and_ends_the_turn() {
    let ws = workspace();
    let mut c = Client::start(&[]);
    let (init, _) = c
        .call(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        )
        .await;
    assert!(init["result"].is_object());
    let (new, _) = c
        .call("session/new", json!({"cwd": ws.path(), "mcpServers": []}))
        .await;
    let r = &new["result"];
    let id = r["sessionId"].as_str().unwrap().to_string();
    assert_eq!(r["modes"]["currentModeId"], "ask");
    assert_eq!(r["configOptions"][0]["id"], "mode");
    assert_eq!(r["configOptions"][1]["currentValue"], "mock");
    let commands = c.next().await;
    let names: Vec<_> = commands["params"]["update"]["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"compact".to_string()), "{names:?}");

    let (done, before) = c
        .call(
            "session/prompt",
            json!({"sessionId": id, "prompt": [{"type": "text", "text": "hello there"}]}),
        )
        .await;
    assert_eq!(done["result"]["stopReason"], "end_turn", "{done}");
    assert!(
        !said(&before, "agent_message_chunk").is_empty(),
        "{before:?}"
    );
    c.hang_up().await;
}

/// Prompt for a write that needs approval, and answer the permission request with `answer`.
/// Returns the prompt's answer and what came before it.
async fn write_with(c: &mut Client, id: &str, answer: Option<&str>) -> (Value, Vec<Value>) {
    let prompt = r#"!tool filesystem__fs_write {"path": "a.txt", "content": "hi\n"}"#;
    let pid = c
        .ask(
            "session/prompt",
            json!({"sessionId": id, "prompt": [{"type": "text", "text": prompt}]}),
        )
        .await;
    let mut seen = vec![];
    loop {
        let m = c.next().await;
        if m["method"] == "session/request_permission" {
            let call = &m["params"]["toolCall"];
            assert_eq!(call["kind"], "edit");
            assert_eq!(call["content"][0]["type"], "diff");
            assert_eq!(call["content"][0]["newText"], "hi\n");
            let kinds: Vec<_> = m["params"]["options"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| o["kind"].clone())
                .collect();
            assert_eq!(kinds, ["allow_once", "allow_always", "reject_once"]);
            let outcome = match answer {
                Some(option) => json!({"outcome": "selected", "optionId": option}),
                None => {
                    // As a client does on cancel: say so, then answer what's pending.
                    c.send(json!({"jsonrpc": "2.0", "method": "session/cancel",
                                  "params": {"sessionId": id}}))
                        .await;
                    json!({"outcome": "cancelled"})
                }
            };
            c.send(json!({"jsonrpc": "2.0", "id": m["id"], "result": {"outcome": outcome}}))
                .await;
        } else if m["id"] == pid && m.get("method").is_none() {
            return (m, seen);
        } else {
            seen.push(m);
        }
    }
}

fn tool_statuses(msgs: &[Value]) -> Vec<String> {
    msgs.iter()
        .filter(|m| m["method"] == "session/update")
        .map(|m| &m["params"]["update"])
        .filter(|u| u.get("toolCallId").is_some())
        .filter_map(|u| u["status"].as_str().map(String::from))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approved_edit_runs() {
    let ws = workspace();
    let mut c = Client::start(&[]);
    let id = c.new_session(ws.path()).await;
    let (done, seen) = write_with(&mut c, &id, Some("allow")).await;
    assert_eq!(done["result"]["stopReason"], "end_turn", "{done}");
    assert_eq!(
        std::fs::read_to_string(ws.path().join("a.txt")).unwrap(),
        "hi\n"
    );
    assert_eq!(
        tool_statuses(&seen).last().unwrap(),
        "completed",
        "{seen:?}"
    );
    c.hang_up().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_denied_edit_does_not_run() {
    let ws = workspace();
    let mut c = Client::start(&[]);
    let id = c.new_session(ws.path()).await;
    let (done, seen) = write_with(&mut c, &id, Some("deny")).await;
    assert_eq!(done["result"]["stopReason"], "end_turn", "{done}");
    assert!(!ws.path().join("a.txt").exists());
    assert_eq!(tool_statuses(&seen).last().unwrap(), "failed", "{seen:?}");
    c.hang_up().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_at_the_permission_prompt_stops_the_turn() {
    let ws = workspace();
    let mut c = Client::start(&[]);
    let id = c.new_session(ws.path()).await;
    let (done, seen) = write_with(&mut c, &id, None).await;
    assert_eq!(done["result"]["stopReason"], "cancelled", "{done}");
    assert!(!ws.path().join("a.txt").exists());
    assert_eq!(tool_statuses(&seen).last().unwrap(), "failed", "{seen:?}");
    // The session takes the next prompt as usual.
    let (next, _) = c
        .call(
            "session/prompt",
            json!({"sessionId": id, "prompt": [{"type": "text", "text": "still there?"}]}),
        )
        .await;
    assert_eq!(next["result"]["stopReason"], "end_turn", "{next}");
    c.hang_up().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_sent_right_after_the_prompt_stops_its_turn() {
    let ws = workspace();
    let mut c = Client::start(&["--mode", "yolo"]);
    let id = c.new_session(ws.path()).await;
    let prompt = r#"!tool filesystem__fs_write {"path": "a.txt", "content": "hi\n"}"#;
    c.next_id += 1;
    let pid = c.next_id;
    // Both in one write, so the cancel reaches the agent before the turn could have started.
    let both = format!(
        "{}\n{}\n",
        json!({"jsonrpc": "2.0", "id": pid, "method": "session/prompt",
               "params": {"sessionId": id, "prompt": [{"type": "text", "text": prompt}]}}),
        json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": id}}),
    );
    c.to.write_all(both.as_bytes()).await.unwrap();
    let (done, _) = c.answer(pid).await;
    assert_eq!(done["result"]["stopReason"], "cancelled", "{done}");
    assert!(!ws.path().join("a.txt").exists());
    c.hang_up().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn in_yolo_mode_nothing_asks() {
    let ws = workspace();
    let mut c = Client::start(&["--mode", "yolo"]);
    let id = c.new_session(ws.path()).await;
    let prompt = r#"!tool filesystem__fs_write {"path": "b.txt", "content": "x\n"}"#;
    let (done, seen) = c
        .call(
            "session/prompt",
            json!({"sessionId": id, "prompt": [{"type": "text", "text": prompt}]}),
        )
        .await;
    assert_eq!(done["result"]["stopReason"], "end_turn");
    assert!(
        seen.iter()
            .all(|m| m["method"] != "session/request_permission")
    );
    // Announced as the model starts the call; where it writes comes once its arguments do.
    let file = json!(ws.path().canonicalize().unwrap().join("b.txt"));
    let calls = [
        updates(&seen, "tool_call"),
        updates(&seen, "tool_call_update"),
    ]
    .concat();
    assert!(
        calls.iter().any(|u| u["locations"][0]["path"] == file),
        "{calls:?}"
    );
    assert!(ws.path().join("b.txt").exists());
    c.hang_up().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_listed_and_loads_with_its_history() {
    let ws = workspace();
    let mut c = Client::start(&[]);
    let id = c.new_session(ws.path()).await;
    let (done, _) = c
        .call(
            "session/prompt",
            json!({"sessionId": id, "prompt": [{"type": "text", "text": "remember the walrus"}]}),
        )
        .await;
    assert_eq!(done["result"]["stopReason"], "end_turn");
    let (closed, _) = c.call("session/close", json!({"sessionId": id})).await;
    assert_eq!(closed["result"], json!({}));

    let (list, _) = c.call("session/list", json!({"cwd": ws.path()})).await;
    let sessions = list["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["sessionId"], id.as_str());
    assert_eq!(sessions[0]["title"], "remember the walrus");
    assert!(sessions[0]["updatedAt"].as_str().unwrap().contains('T'));

    let (loaded, replayed) = c
        .call(
            "session/load",
            json!({"sessionId": id, "cwd": ws.path(), "mcpServers": []}),
        )
        .await;
    assert_eq!(
        loaded["result"]["modes"]["currentModeId"], "ask",
        "{loaded}"
    );
    assert_eq!(said(&replayed, "user_message_chunk"), "remember the walrus");
    assert!(!said(&replayed, "agent_message_chunk").is_empty());
    let (again, _) = c
        .call(
            "session/prompt",
            json!({"sessionId": id, "prompt": [{"type": "text", "text": "and now?"}]}),
        )
        .await;
    assert_eq!(again["result"]["stopReason"], "end_turn");

    let (unknown, _) = c
        .call(
            "session/load",
            json!({"sessionId": "nope", "cwd": ws.path(), "mcpServers": []}),
        )
        .await;
    assert_eq!(unknown["error"]["code"], RpcError::NOT_FOUND);

    // Two loads at once: one starts the session, the other is turned away.
    let load = json!({"sessionId": id, "cwd": ws.path(), "mcpServers": []});
    let first = c.ask("session/load", load.clone()).await;
    let second = c.ask("session/load", load).await;
    let mut answers = vec![];
    while answers.len() < 2 {
        let m = c.next().await;
        if (m["id"] == first || m["id"] == second) && m.get("method").is_none() {
            answers.push(m);
        }
    }
    let failed: Vec<_> = answers
        .iter()
        .filter(|a| a.get("error").is_some())
        .collect();
    assert_eq!(failed.len(), 1, "{answers:?}");
    assert_eq!(failed[0]["error"]["code"], RpcError::INVALID_PARAMS);
    c.hang_up().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mode_is_a_config_option_and_a_session_mode() {
    let ws = workspace();
    let mut c = Client::start(&[]);
    let id = c.new_session(ws.path()).await;
    let (set, _) = c
        .call(
            "session/set_config_option",
            json!({"sessionId": id, "configId": "mode", "value": "plan"}),
        )
        .await;
    assert_eq!(set["result"]["configOptions"][0]["currentValue"], "plan");
    let changed = c.next().await;
    assert_eq!(
        changed["params"]["update"]["sessionUpdate"],
        "current_mode_update"
    );
    assert_eq!(changed["params"]["update"]["currentModeId"], "plan");

    let (bad, _) = c
        .call(
            "session/set_config_option",
            json!({"sessionId": id, "configId": "mode", "value": "chaos"}),
        )
        .await;
    assert_eq!(bad["error"]["code"], RpcError::INVALID_PARAMS);
    let (set, _) = c
        .call(
            "session/set_mode",
            json!({"sessionId": id, "modeId": "auto-edit"}),
        )
        .await;
    assert_eq!(set["result"], json!({}));
    c.hang_up().await;
}

// On Windows the project's prompt template isn't listed to the editor, and the cause isn't found
// yet (the same prompts load in a normal session's tests); known issue, see the README.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn slash_commands_run_in_the_engine() {
    let ws = workspace();
    std::fs::create_dir_all(ws.path().join(".lumo/prompts")).unwrap();
    std::fs::write(
        ws.path().join(".lumo/prompts/greet.md"),
        "---\ndescription: Say hello\n---\nSay hello to $ARGUMENTS",
    )
    .unwrap();
    let mut c = Client::start(&[]);
    lumo_core::trust::trust_folder(ws.path()).unwrap();
    let (init, _) = c
        .call(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        )
        .await;
    assert!(init["result"].is_object());
    let (new, _) = c
        .call("session/new", json!({"cwd": ws.path(), "mcpServers": []}))
        .await;
    let id = new["result"]["sessionId"].as_str().unwrap().to_string();
    let commands = c.next().await;
    let listed = &commands["params"]["update"]["availableCommands"];
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "greet"),
        "{listed}"
    );

    let (done, before) = c
        .call(
            "session/prompt",
            json!({"sessionId": id, "prompt": [{"type": "text", "text": "/terse off"}]}),
        )
        .await;
    assert_eq!(done["result"]["stopReason"], "end_turn");
    assert_eq!(
        said(&before, "agent_message_chunk"),
        "Full replies from now on."
    );

    let (done, before) = c
        .call(
            "session/prompt",
            json!({"sessionId": id, "prompt": [{"type": "text", "text": "/greet the walrus"}]}),
        )
        .await;
    assert_eq!(done["result"]["stopReason"], "end_turn");
    assert!(!said(&before, "agent_message_chunk").is_empty());
    let (list, _) = c.call("session/list", json!({"cwd": ws.path()})).await;
    assert_eq!(
        list["result"]["sessions"][0]["title"],
        "Say hello to the walrus"
    );
    c.hang_up().await;
}

#[test]
fn files_in_the_workspace_become_mentions() {
    let ws = workspace();
    let root = ws.path().canonicalize().unwrap();
    std::fs::write(root.join("my file.rs"), "fn main() {}").unwrap();
    let uri = url::Url::from_file_path(root.join("my file.rs")).unwrap();
    let (text, images) = input(
        &[
            json!({"type": "text", "text": "look at"}),
            json!({"type": "resource_link", "uri": uri.as_str(), "name": "my file.rs"}),
            json!({"type": "resource", "resource": {"uri": "zed://selection", "text": "let x = 1;"}}),
        ],
        &root,
    )
    .unwrap();
    assert!(text.starts_with("look at @\"my file.rs\" "), "{text}");
    assert!(
        text.contains("zed://selection:\n```\nlet x = 1;\n```"),
        "{text}"
    );
    assert!(images.is_empty());
    assert_eq!(mention("file:///elsewhere/x.rs", &root), None);
    assert!(input(&[json!({"type": "audio", "data": ""})], &root).is_err());
}

#[test]
fn client_mcp_servers_are_taken_as_the_users() {
    let servers = mcp_servers(&json!([
        {"name": "my tools", "command": "/bin/tools", "args": ["--stdio"],
         "env": [{"name": "TOKEN", "value": "t"}]},
        {"type": "http", "name": "remote", "url": "https://example.com/mcp", "headers": []},
    ]))
    .unwrap();
    assert_eq!(servers[0].name, "my_tools");
    assert_eq!(servers[0].display_name, "my tools");
    let lumo_core::mcp::Transport::Stdio { env, args, .. } = &servers[0].transport else {
        panic!()
    };
    assert_eq!(env["TOKEN"], "t");
    assert_eq!(args, &["--stdio"]);
    assert!(matches!(
        servers[1].transport,
        lumo_core::mcp::Transport::Http { .. }
    ));
    assert!(mcp_servers(&json!([{"type": "sse", "name": "x", "url": "u"}])).is_err());
}
