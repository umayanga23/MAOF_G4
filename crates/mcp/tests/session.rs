//! Talks to a real child process (examples/fake_server.rs) over stdio.
use mcp::{Field, Session};
use serde_json::json;

fn server() -> String {
    let mut p = std::env::current_exe().unwrap();
    p.pop();
    p.pop();
    p.join("examples").join(format!("fake_server{}", std::env::consts::EXE_SUFFIX)).display().to_string()
}

#[tokio::test]
async fn starts_lists_calls_and_reports_a_crash() {
    std::env::set_var("MAOF_PRIVATE", "yes");
    let fields = vec![
        Field { name: "FAKE_KEY".into(), secret: true, required: true, value: "hunter2-secret".into(), ..Default::default() },
        Field { name: "ARG_1_ROOT".into(), argument: true, value: "C:\\a b".into(), ..Default::default() },
    ];
    let folder = std::env::temp_dir().join(format!("maof-mcp-session-{}", std::process::id()));
    let s = Session::start(&server(), &["--root".into(), "${ARG_1_ROOT}".into()], &fields, &folder).await.unwrap();
    let tools = s.tools().await.unwrap();
    assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["echo", "send_note", "crash"]);
    assert!(tools[1].always_ask);
    let (ok, text) = s.call("echo", &json!({"text": "héllo"})).await.unwrap();
    assert!(ok && text.starts_with("héllo #1") && text.contains("a b"), "{text}");
    assert!(text.contains("private=false"), "the app's own variables are not passed on: {text}");
    assert!(!text.contains("hunter2") && text.contains("•••"), "{text}");
    assert_eq!(s.call("send_note", &json!({})).await.unwrap(), (false, "no such note".into()));
    let e = s.call("crash", &json!({})).await.unwrap_err();
    assert!(e.contains("stopped") && !e.contains("hunter2"), "{e}");
    assert!(s.closed());
    drop(s);
    let _ = std::fs::remove_dir_all(folder);

    let e = Session::start("no-such-program-here", &[], &[], &std::env::temp_dir()).await.err().unwrap();
    assert!(e.contains("not installed"), "{e}");
}
