use super::*;
use harxes_core_domain::domain::value_objects::ToolCall;
use ratatui::{backend::TestBackend, Terminal};

/// An app with no provider, drawing to memory.
fn app() -> App {
    let dir = std::env::temp_dir().join(format!("hx-tui-{}", std::process::id()));
    let (events_tx, events_rx) = mpsc::channel();
    let (background_tx, background_rx) = mpsc::channel();
    let mut chat = Chat::new();
    chat.coding = true;
    chat.model = "test-model".into();
    chat.workspace = Some(PathBuf::from("/project"));
    App {
        runtime: tokio::runtime::Runtime::new().unwrap(),
        chat,
        config_store: JsonConfigStore::new(&dir),
        store: JsonSessionStore::new(&dir),
        events_tx,
        events_rx,
        background_tx,
        background_rx,
        turn_sequence: 0,
        editor: Editor::default(),
        commands: vec![("review".into(), "# Review the diff".into())],
        files: vec!["src/main.rs".into(), "README.md".into()],
        suggestions: Vec::new(),
        suggestion: 0,
        dismissed: None,
        models: None,
        menu: None,
        approval: None,
        notes: Vec::new(),
        toast: None,
        title: None,
        budget: None,
        branch: None,
        detail: false,
        palette: Palette::new(true),
        top: None,
        content_rows: 0,
        view_rows: 0,
        revision: 0,
        cache: draw::Cache::default(),
        login: None,
        prompt: None,
        selection: None,
        selected_text: String::new(),
        focused: true,
        truecolor: true,
        quit: false,
    }
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
            row.trim_end().to_string() + "\n"
        })
        .collect()
}

fn press(app: &mut App, code: KeyCode) {
    app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn approval(kind: RequestKind, word: Option<&str>) -> Approval {
    Approval {
        description: "run bash \"cargo test\"".into(),
        kind,
        word: word.map(String::from),
        selected: 0,
        scroll: 0,
        ready_at: Instant::now(),
    }
}

#[test]
fn a_conversation_fits_every_window_size() {
    let mut app = app();
    let mut asked = Message::assistant_with_tools(vec![ToolCall {
        id: "a".into(),
        name: "Edit".into(),
        arguments: r#"{"path":"src/main.rs","old_string":"hi","new_string":"xin chào các bạn"}"#
            .into(),
    }]);
    asked.content =
        "Sửa lời chào trong `src/main.rs`:\n\n- một việc khá dài để phải xuống dòng".into();
    app.chat.transcript = vec![
        Message::new(Role::User, "đổi lời chào giúp mình với nhé"),
        asked,
        Message::tool_result("a", "edit applied"),
        Message::new(Role::Assistant, "Xong."),
    ];
    for width in [20, 40, 80, 200] {
        for height in [6, 12, 40] {
            app.revision += 1;
            screen(&mut app, width, height);
        }
    }
    let shown = screen(&mut app, 80, 40);
    assert!(shown.contains("❯ đổi lời chào"), "{shown}");
    assert!(shown.contains("⏺ Update(src/main.rs)"), "{shown}");
    assert!(shown.contains("+xin chào các bạn"), "{shown}");
    assert!(shown.contains("⏺ Xong."), "{shown}");
}

#[test]
fn scrolling_up_stays_put_and_esc_returns_to_the_end() {
    let mut app = app();
    let long = (0..100).map(|n| format!("- row {n}\n")).collect::<String>();
    app.chat.transcript = vec![Message::new(Role::Assistant, long)];
    assert!(screen(&mut app, 40, 20).contains("row 99"));
    press(&mut app, KeyCode::PageUp);
    let shown = screen(&mut app, 40, 20);
    assert!(
        !shown.contains("row 99") && shown.contains("Scrolled up"),
        "{shown}"
    );
    app.scroll(-10_000);
    assert!(screen(&mut app, 40, 20).contains("✻ Harxes"));
    press(&mut app, KeyCode::Esc);
    assert!(screen(&mut app, 40, 20).contains("row 99"));
}

#[test]
fn the_picker_completes_commands_and_files() {
    let mut app = app();
    type_text(&mut app, "/rev");
    let shown = screen(&mut app, 80, 20);
    assert!(
        shown.contains("/revert") && shown.contains("/review"),
        "{shown}"
    );
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.editor.text(), "/review ");
    app.editor.set("");
    type_text(&mut app, "read @main");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.text(), "read @src/main.rs ");
}

#[test]
fn unknown_commands_are_not_sent_to_the_agent() {
    let mut app = app();
    assert!(app.run_command("/nope"));
    assert!(!app.run_command("/tmp/x is broken, why?"));
    assert!(!app.run_command("/review"));
    assert!(!app.run_command("hello"));
}

#[test]
fn approvals_offer_only_what_applies() {
    let edit = approval(RequestKind::Edit, None).options();
    assert_eq!(edit.len(), 3);
    assert!(edit[1].contains("accept all edits"));
    let command = approval(RequestKind::Command, Some("cargo")).options();
    assert!(command[1].contains("never ask again for cargo"));
    assert_eq!(
        approval(RequestKind::Command, None).options(),
        ["Yes", "No"]
    );
}

#[test]
fn typing_when_a_request_appears_does_not_answer_it() {
    let mut app = app();
    let mut request = approval(RequestKind::Command, Some("cargo"));
    request.ready_at = Instant::now() + APPROVAL_DELAY;
    app.approval = Some(request);
    type_text(&mut app, "yes 1");
    press(&mut app, KeyCode::Enter);
    assert!(app.approval.is_some());
    assert_eq!(app.editor.text(), "yes 1");
    let shown = screen(&mut app, 60, 20);
    assert!(shown.contains("Run this command?"), "{shown}");
    assert!(shown.contains("cargo test"), "{shown}");
}

#[test]
fn a_long_request_can_be_read_to_the_end() {
    let mut app = app();
    let mut request = approval(RequestKind::Edit, None);
    let diff: String = (0..900).map(|n| format!("+line {n}\n")).collect();
    request.description = format!("Review proposed edit of a.rs:\n{diff}");
    app.approval = Some(request);
    let shown = screen(&mut app, 60, 30);
    assert!(
        shown.contains("+line 0") && shown.contains("of 900 rows"),
        "{shown}"
    );
    app.scroll(10_000);
    let shown = screen(&mut app, 60, 30);
    assert!(
        shown.contains("+line 899") && shown.contains("3. No"),
        "{shown}"
    );
}

#[test]
fn replay_never_stops_between_a_call_and_its_result() {
    let call = ToolCall {
        id: "a".into(),
        name: "Bash".into(),
        arguments: "{}".into(),
    };
    let transcript = [
        Message::new(Role::System, "s"),
        Message::new(Role::User, "hi"),
        Message::assistant_with_tools(vec![call]),
        Message::tool_result("a", "ok"),
        Message::new(Role::Assistant, "done"),
    ];
    assert_eq!(replay_steps(&transcript), [2, 4, 5]);
}

#[test]
fn entering_a_key_never_reaches_the_chat() {
    let mut app = app();
    app.editor.set("/login");
    app.update_suggestions();
    app.handle_key(KeyCode::Enter.into());
    // The menu opens at once, so nothing typed next can become a message.
    assert!(app.menu.is_some());
    app.menu = None;
    app.connect_provider("nonsense");
    assert!(app.prompt.is_none());
    app.connect_provider("gemini");
    app.handle(Event::Paste("sk-secret".into()));
    assert!(app.editor.is_empty());
    assert_eq!(app.prompt.as_ref().unwrap().shown(), "•••••••••");
    app.handle_key(KeyCode::Esc.into());
    assert!(app.prompt.is_none());
}
