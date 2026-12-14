mod key_map;
mod terminal_element;
mod terminal_view;
mod theme;
mod workspace;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;
use term::Config;
use tracing_subscriber::EnvFilter;

use crate::terminal_view::AppOptions;
use crate::workspace::WorkspaceView;

fn parse_cli_options() -> AppOptions {
    let mut audit_keys = std::env::var_os("VIMINAL_AUDIT_KEYS").is_some();
    let mut win32_input_mode = false;
    let mut shell_program = None;
    let mut theme_override = None;
    let mut session_name = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--audit-keys" => audit_keys = true,
            "--win32-input" => win32_input_mode = true,
            "--shell" => {
                shell_program = args.next();
            }
            "--theme" => {
                theme_override = args.next();
            }
            "--session" => {
                session_name = args.next();
            }
            _ => {}
        }
    }

    AppOptions {
        audit_keys,
        win32_input_mode,
        shell_program,
        theme_override,
        session_name,
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let options = parse_cli_options();
    let (config, config_err) = Config::load_or_default();
    if let Some(ref err) = config_err {
        tracing::warn!(error = %err, "config load error; using defaults");
    }
    let conpty = term::detect_conpty_backend();
    tracing::info!(?options, theme = %config.theme, ?conpty, "starting Viminal");

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1160.0), px(740.0)), cx);
        let opts = options.clone();
        let cfg = config.clone();
        let toast = config_err.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Viminal".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| WorkspaceView::new(cfg, opts, toast, window, cx)),
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}
