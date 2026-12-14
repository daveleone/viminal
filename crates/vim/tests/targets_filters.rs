mod common;
use common::H;
use vim::{Effect, ExCmd, Mode};

#[test]
fn targets_follow_hint_boundaries() {
    for (cols, line, row, col, expected) in [
        (
            80,
            "go (https://example.org/a), now",
            0,
            0,
            "https://example.org/a",
        ),
        (80, "abcdef0 src/file.rs:9:3", 0, 12, "src/file.rs:9:3"),
        (80, r"C:\src\lib.rs:12:8", 0, 5, r"C:\src\lib.rs:12:8"),
        (
            10,
            "go https://example.org/test",
            1,
            4,
            "https://example.org/test",
        ),
        (80, "commit abcd123.", 0, 1, "abcd123"),
    ] {
        for keys in ["yiu", "yau", "viuy"] {
            let mut h = H::new(cols, &[line]).normal_at(row, col);
            h.feed(keys);
            assert_eq!(h.yank_text(), expected);
        }
    }
}

#[test]
fn no_target_after_cursor_on_logical_line() {
    for keys in ["yiu", "viu"] {
        let mut h = H::new(80, &["abcdef0 plain", "https://other"]).normal_at(0, 10);
        h.feed(keys);
        assert!(h.bell());
        assert!(h.yanked().is_none());
    }
}

#[test]
fn filters_keep_only_the_current_range() {
    for keys in ["vl", "Vj", "<C-v>jl"] {
        let mut h = H::new(80, &["one", "two"]).normal_at(0, 0);
        h.feed(keys);
        let selection = Some(h.e.selection().unwrap());
        h.feed(":");
        assert_eq!(h.e.command_line(), Some("'<,'>"));
        h.feed("!sort -u | head<CR>");
        assert!(h.has(&Effect::ExCommand(ExCmd::ShellFilter {
            cmd: "sort -u | head".into(),
            selection
        })));
        assert_eq!(h.e.mode(), Mode::Normal);
        assert!(h.e.selection().is_none());
        for prefix in ["", "v:<Esc>", "V:clear<CR>"] {
            h.feed(&format!("{prefix}:!echo hello<CR>"));
            assert!(h.has(&Effect::ExCommand(ExCmd::ShellFilter {
                cmd: "echo hello".into(),
                selection: None
            })));
        }
    }
}
