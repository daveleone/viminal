//! Live PTY diagnostic integration test (ignored by default; run with `--ignored --nocapture`).

use std::time::{Duration, Instant};

use term::{PromptEditResponse, RenderSnapshot, SessionConfig, TermEvent, TerminalSession};

#[test]
#[ignore]
fn live_pty_powershell_vi_mode_probe() {
    let session = TerminalSession::spawn(SessionConfig::default()).expect("spawn");
    let rx = session.events();
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(ev) => {
                if !matches!(ev, TermEvent::Wakeup) {
                    events.push(format!("{ev:?}"));
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    println!("INITIAL EVENTS: {events:?}");
    println!("ZONES: {:?}", session.zones());
    println!("SHELL_VI_MODE: {:?}", session.shell_vi_mode());

    let mut snap = RenderSnapshot::new();
    session.take_snapshot(&mut snap);
    for r in 0..8.min(snap.rows) {
        let line: String = snap.row_cells(r).iter().map(|c| c.ch).collect();
        let trimmed = line.trim_end();
        if !trimmed.is_empty() {
            println!("ROW {r}: {trimmed:?}");
        }
    }

    // Pressing O on an empty prompt should enter Insert mode cleanly without spawning `>>` lines
    session.write_bytes(b"O".to_vec());
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(session.shell_vi_mode(), term::ShellViMode::Insert);
    session.write_bytes(vec![0x1b]);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(session.shell_vi_mode(), term::ShellViMode::Normal);

    // Try typing 'h' in Normal (no-op), then 'ihello', then Esc
    session.write_bytes(b"h".to_vec());
    std::thread::sleep(Duration::from_millis(250));
    session.write_bytes(b"ihello".to_vec());
    std::thread::sleep(Duration::from_millis(250));
    session.write_bytes(vec![0x1b]);
    std::thread::sleep(Duration::from_millis(250));
    while let Ok(ev) = rx.try_recv() {
        if !matches!(ev, TermEvent::Wakeup) {
            events.push(format!("{ev:?}"));
        }
    }
    println!("AFTER KEYS EVENTS: {events:?}");
    println!("AFTER SHELL_VI_MODE: {:?}", session.shell_vi_mode());
    session.take_snapshot(&mut snap);
    for r in 0..8.min(snap.rows) {
        let line: String = snap.row_cells(r).iter().map(|c| c.ch).collect();
        let trimmed = line.trim_end();
        if !trimmed.is_empty() {
            println!("AFTER ROW {r}: {trimmed:?}");
            assert!(
                !trimmed.starts_with(">>"),
                "unexpected continuation prompt: {trimmed:?}"
            );
        }
    }

    // Clear line and type a long wrapped command and inspect every row + cursor!
    session.write_bytes(vec![0x03]); // Ctrl-C
    std::thread::sleep(Duration::from_millis(300));
    session.write_bytes(b"i".to_vec());
    std::thread::sleep(Duration::from_millis(100));
    session.write_bytes(
        b"as;ldas;lda da;sldaoiksdadk saodk asodkao dakodkaodka oakdoaskodkaoaskdoakdsoakdaoskdsaokdaodakdoakdoaksd*o".to_vec(),
    );
    std::thread::sleep(Duration::from_millis(400));
    session.write_bytes(vec![0x1b]);
    std::thread::sleep(Duration::from_millis(250));
    session.take_snapshot(&mut snap);
    println!(
        "WRAPPED SNAP: cols={} rows={} history={} display_offset={} cursor={:?}",
        snap.cols, snap.rows, snap.history_size, snap.display_offset, snap.cursor
    );
    for r in 0..6.min(snap.rows) {
        let line: String = snap.row_cells(r).iter().map(|c| c.ch).collect();
        println!("WRAPPED ROW {r}: {:?}", line.trim_end());
    }
}

#[test]
#[ignore]
fn live_pty_prompt_bridge_round_trip() {
    let session = TerminalSession::spawn(SessionConfig::default()).expect("spawn");
    let rx = session.events();

    // Wait for PowerShell integration hello + initial prompt ready
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Ok(ev) = rx.try_recv()
            && matches!(ev, TermEvent::PromptReady)
            && session.shell_integration_active()
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready, "shell integration never reported ready");
    std::thread::sleep(Duration::from_millis(300));

    // Type a command in Insert mode, then trigger the live Prompt-Editor Bridge
    session.write_bytes(b"iecho before_bridge".to_vec());
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        session.trigger_prompt_edit(false),
        "trigger_prompt_edit returned false"
    );

    let req_deadline = Instant::now() + Duration::from_secs(4);
    let mut received_req = None;
    while Instant::now() < req_deadline {
        if let Ok(TermEvent::PromptEditRequest(req)) = rx.try_recv() {
            received_req = Some(req);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let req = received_req.expect("did not receive PromptEditRequest from PowerShell");
    assert_eq!(req.buffer, "echo before_bridge");
    assert_eq!(req.cursor, "echo before_bridge".len());

    // Replace + Execute via the out-of-band Named Pipe!
    session.respond_prompt_edit(
        req.req_id,
        PromptEditResponse::Execute {
            cursor: 0,
            buffer: "echo after_bridge_ok".into(),
        },
    );

    let out_deadline = Instant::now() + Duration::from_secs(4);
    let mut found = false;
    let mut snap = RenderSnapshot::new();
    while Instant::now() < out_deadline {
        session.take_snapshot(&mut snap);
        for r in 0..snap.rows {
            let line: String = snap.row_cells(r).iter().map(|c| c.ch).collect();
            if line.trim() == "after_bridge_ok" {
                found = true;
                break;
            }
        }
        if found {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        found,
        "expected 'after_bridge_ok' output after Prompt Bridge Execute"
    );
}
