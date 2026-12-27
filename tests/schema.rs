//! Checks what we send to Codex against its published schema.

use agent_hub::agent::Choice;
use agent_hub::codex::protocol::*;
use agent_hub::delegation::McpServer;
use agent_hub::model::{Access, Decision, Origin, Provider, Thread};
use serde_json::Value;

fn check(file: &str, sent: &Value) {
    let path = format!("{}/tests/schema/{file}.json", env!("CARGO_MANIFEST_DIR"));
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for key in sent.as_object().unwrap().keys() {
        assert!(schema["properties"].get(key).is_some(), "{file} has no field {key}");
    }
    for key in schema["required"].as_array().into_iter().flatten() {
        assert!(sent.get(key.as_str().unwrap()).is_some(), "{file} needs {key}");
    }
}

/// Whether `word` appears in the schema as an allowed value.
fn allows(file: &str, word: &str) -> bool {
    fn find(v: &Value, word: &str) -> bool {
        match v {
            Value::Object(o) => {
                o.get("enum").and_then(Value::as_array).is_some_and(|e| e.iter().any(|x| x == word))
                    || o.values().any(|v| find(v, word))
            }
            Value::Array(a) => a.iter().any(|v| find(v, word)),
            _ => false,
        }
    }
    let path = format!("{}/tests/schema/{file}.json", env!("CARGO_MANIFEST_DIR"));
    find(&serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap(), word)
}

#[test]
fn requests_match_the_schema() {
    check("InitializeParams", &initialize());
    check(
        "TurnStartParams",
        &start_turn("t", "m", "hi", &Choice { model: None, effort: Some("low".into()) }),
    );
    check("ThreadTurnsListParams", &newest_turn("t"));
    check("ThreadReadParams", &read_thread("t"));
    check("ThreadUnsubscribeParams", &unsubscribe("t"));
    check("TurnSteerParams", &steer("t", "u", "m", "hi"));
    check("TurnInterruptParams", &interrupt("t", "u"));
    check("ThreadBackgroundTerminalsCleanParams", &clean_terminals("t"));
    let mcp = McpServer { command: "hub".into(), args: vec![] };
    for access in [Access::ReadOnly, Access::Workspace, Access::Full] {
        let origin = Origin { thread_id: "o".into(), native_id: "n".into(), cwd: "/w".into() };
        for (native_id, forked_from, file) in [
            (None, None, "ThreadStartParams"),
            (Some("t".to_owned()), None, "ThreadResumeParams"),
            (Some("t".to_owned()), Some(origin.clone()), "ThreadResumeParams"),
            (None, Some(origin), "ThreadForkParams"),
        ] {
            let t = Thread {
                id: "x".into(),
                provider: Provider::Codex,
                cwd: "/tmp".into(),
                model: Some("m".into()),
                effort: None,
                access,
                native_id,
                worktree: None,
                delegate: false,
                parent_turn: None,
                forked_from,
                title: None,
            };
            let (_, p) = open_thread(&t, Some(&mcp));
            check(file, &p);
            assert_eq!(p["approvalsReviewer"], "user");
            for key in ["sandbox", "approvalPolicy", "approvalsReviewer"] {
                assert!(allows(file, p[key].as_str().unwrap()), "{file} does not allow {}", p[key]);
            }
        }
    }
}

#[test]
fn approval_answers_match_the_schema() {
    for file in ["CommandExecutionRequestApprovalResponse", "FileChangeRequestApprovalResponse"] {
        for d in [Decision::Accept, Decision::AcceptForSession, Decision::Decline] {
            let answer = approval_answer(d);
            check(file, &answer);
            assert!(allows(file, answer["decision"].as_str().unwrap()));
        }
    }
}
