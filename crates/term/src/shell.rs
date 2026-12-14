//! Shell detection, per-pane 128-bit `VIMINAL_NONCE` generation, and embedded
//! shell integration hooks (OSC 133 + PSReadLine/ZLE/Fish/Bash vi-mode sync).

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use alacritty_terminal::tty::Shell;

#[cfg(windows)]
use crate::prompt_bridge::base64_encode;

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generate a per-pane 128-bit random hex nonce for authenticating private `OSC 7777` frames.
pub fn generate_nonce() -> String {
    let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;

    let mut h1 = RandomState::new().build_hasher();
    h1.write_u64(seq);
    h1.write_u64(nanos);
    h1.write_u64(pid);
    let a = h1.finish();

    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(a.rotate_left(17));
    h2.write_u64(seq.wrapping_mul(0x9e3779b97f4a7c15));
    let b = h2.finish();

    format!("{a:016x}{b:016x}")
}

/// Interactive Zsh .zshrc shim. Restore the user's startup directory before
/// loading their configuration, including the distinction between empty and unset.
pub const ZSH_INIT_SCRIPT: &str = r#"
typeset -g __viminal_nonce=$VIMINAL_NONCE
typeset -g __viminal_ipc=$VIMINAL_IPC
typeset -gi __viminal_req=0
unset VIMINAL_NONCE VIMINAL_IPC
if (( ${+VIMINAL_ORIG_ZDOTDIR} )); then
  export ZDOTDIR=$VIMINAL_ORIG_ZDOTDIR
else
  unset ZDOTDIR
fi
unset VIMINAL_ORIG_ZDOTDIR
[[ -r ${ZDOTDIR-$HOME}/.zshrc ]] && source "${ZDOTDIR-$HOME}/.zshrc"
autoload -Uz add-zsh-hook add-zle-hook-widget
__viminal_preexec() {
  typeset -g __viminal_running=1
  printf '\033]133;C\007'
}
__viminal_precmd() {
  local code=$?
  if [[ -n $__viminal_running ]]; then
    printf '\033]133;D;%d\007' "$code"
    unset __viminal_running
  fi
  printf '\033]7;file://localhost%s\007\033]133;A\007' "$PWD"
  local marker=$'%{\033]133;B\007%}'
  [[ $PROMPT == *"$marker" ]] || PROMPT+=$marker
}
__viminal_mode() {
  printf '\033]7777;%s;vi-mode=%s\007' "$__viminal_nonce" "$KEYMAP"
}
__viminal_edit_prompt() {
  [[ -p $__viminal_ipc ]] || return
  (( __viminal_req++ ))
  local b64
  b64=$(printf '%s' "$BUFFER" | base64 | tr -d '\r\n')
  printf '\033]7777;%s;edit-start;req=%d;cursor=%d;buf=%s\007' "$__viminal_nonce" "$__viminal_req" "$CURSOR" "$b64"
  local action cur payload
  IFS=' ' read -r action cur payload < "$__viminal_ipc" || return
  if [[ $action == replace || $action == execute ]]; then
    BUFFER=$(printf '%s' "$payload" | base64 -d 2>/dev/null || printf '%s' "$payload" | base64 -D 2>/dev/null)
    CURSOR=${cur:-0}
    zle redisplay
    [[ $action == execute ]] && zle accept-line
  fi
}
zle -N __viminal_edit_prompt
bindkey -M vicmd '\e[7777;1~' __viminal_edit_prompt
bindkey -M viins '\e[7777;1~' __viminal_edit_prompt
bindkey -M emacs '\e[7777;1~' __viminal_edit_prompt
add-zsh-hook precmd __viminal_precmd
add-zsh-hook preexec __viminal_preexec
add-zle-hook-widget keymap-select __viminal_mode
add-zle-hook-widget line-init __viminal_mode
printf '\033]7777;%s;hello\007' "$__viminal_nonce"
"#;

/// Bash 4.4+ interactive rcfile. PS0 runs after reading a command and
/// before execution, without installing a DEBUG trap.
pub const BASH_INIT_SCRIPT: &str = r#"
__viminal_nonce=$VIMINAL_NONCE
__viminal_ipc=$VIMINAL_IPC
__viminal_req=0
unset VIMINAL_NONCE VIMINAL_IPC
[[ -r ~/.bashrc ]] && source ~/.bashrc
__viminal_prompt() {
  local code=$?
  if [[ -n ${__viminal_ready-} ]]; then
    printf '\033]133;D;%d\007' "$code"
  fi
  __viminal_ready=1
  printf '\033]7;file://localhost%s\007\033]133;A\007' "$PWD"
  return "$code"
}
__viminal_edit_prompt() {
  [[ -p ${__viminal_ipc-} ]] || return
  (( __viminal_req++ ))
  local b64
  b64=$(printf '%s' "$READLINE_LINE" | base64 | tr -d '\r\n')
  printf '\033]7777;%s;edit-start;req=%d;cursor=%d;buf=%s\007' "$__viminal_nonce" "$__viminal_req" "${READLINE_POINT:-0}" "$b64"
  local action cur payload
  IFS=' ' read -r action cur payload < "$__viminal_ipc" || return
  if [[ $action == replace || $action == execute ]]; then
    READLINE_LINE=$(printf '%s' "$payload" | base64 -d 2>/dev/null || printf '%s' "$payload" | base64 -D 2>/dev/null)
    READLINE_POINT=${cur:-0}
  fi
}
PROMPT_COMMAND=(__viminal_prompt "${PROMPT_COMMAND[@]}")
PS1+='\[\e]133;B\a\]'
PS0=$'\033]133;C\007'"${PS0-}"
bind 'set show-mode-in-prompt on'
bind "set vi-ins-mode-string \"\\1\\e]7777;$__viminal_nonce;vi-mode=insert\\a\\2\""
bind "set vi-cmd-mode-string \"\\1\\e]7777;$__viminal_nonce;vi-mode=normal\\a\\2\""
bind -x '"\e[7777;1~": __viminal_edit_prompt'
printf '\033]7777;%s;hello\007' "$__viminal_nonce"
"#;

/// Fish interactive initialization, preserving the user's prompt function.
pub const FISH_INIT_SCRIPT: &str = r#"
set -gu __viminal_nonce $VIMINAL_NONCE
set -gu __viminal_ipc $VIMINAL_IPC
set -gu __viminal_req 0
set -e VIMINAL_NONCE VIMINAL_IPC
functions -c fish_prompt __viminal_original_prompt
function fish_prompt
    set -l original (__viminal_original_prompt | string collect)
    printf '\033]7;file://localhost%s\007\033]133;A\007%s\033]133;B\007' "$PWD" "$original"
end
function __viminal_preexec --on-event fish_preexec
    printf '\033]133;C\007'
end
function __viminal_postexec --on-event fish_postexec
    printf '\033]133;D;%d\007' $status
end
function __viminal_mode --on-variable fish_bind_mode
    printf '\033]7777;%s;vi-mode=%s\007' "$__viminal_nonce" "$fish_bind_mode"
end
function __viminal_edit_prompt
    test -p "$__viminal_ipc"; or return
    set -g __viminal_req (math $__viminal_req + 1)
    set -l buf (commandline | string collect)
    set -l cur (commandline -C)
    set -l b64 (printf '%s' "$buf" | base64 | tr -d '\r\n')
    printf '\033]7777;%s;edit-start;req=%d;cursor=%d;buf=%s\007' "$__viminal_nonce" "$__viminal_req" "$cur" "$b64"
    read -l action new_cur payload < "$__viminal_ipc"; or return
    if test "$action" = replace -o "$action" = execute
        set -l decoded (printf '%s' "$payload" | base64 -d 2>/dev/null | string collect)
        commandline -r -- "$decoded"
        commandline -C "$new_cur"
        commandline -f repaint
        if test "$action" = execute
            commandline -f execute
        end
    end
end
bind \e\[7777\;1~ __viminal_edit_prompt
bind -M insert \e\[7777\;1~ __viminal_edit_prompt
printf '\033]7777;%s;hello\007' "$__viminal_nonce"
__viminal_mode
"#;

/// PowerShell (5.1 and 7+) bootstrap snippet passed via `-EncodedCommand` (UTF-16LE base64,
/// immune to Windows command-line quoting/newline mangling and ExecutionPolicy):
/// - Captures & unsets `VIMINAL_NONCE` and `VIMINAL_IPC` so child processes never inherit them
/// - Imports `PSReadLine`, enables `-EditMode Vi`, and emits `OSC 7777;<nonce>;vi-mode=...`
/// - Registers the live Prompt-Editor Bridge (`Ctrl+Alt+F12`) over the per-pane Named Pipe
/// - Wraps existing `prompt` to emit `OSC 133;A/B/D` using `[char]27`/`[char]7` (PS 5.1 + 7 safe)
#[cfg(windows)]
const PWSH_INIT_SCRIPT: &str = r#"
$global:__viminal_nonce = $env:VIMINAL_NONCE
$global:__viminal_ipc = $env:VIMINAL_IPC
$global:__viminal_req = 0
Remove-Item Env:VIMINAL_NONCE -ErrorAction SilentlyContinue
Remove-Item Env:VIMINAL_IPC -ErrorAction SilentlyContinue
$global:__viminal_esc = [char]27
$global:__viminal_bel = [char]7
$global:__viminal_first_prompt = $true
[Console]::Write("$global:__viminal_esc]7777;$global:__viminal_nonce;hello$global:__viminal_bel")
$global:__viminal_edit_prompt = {
  param($key, $arg)
  if ([string]::IsNullOrEmpty($global:__viminal_ipc)) { return }
  $line = $null; $cursor = $null
  [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line, [ref]$cursor)
  if ($null -eq $line) { $line = "" }
  $b64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($line))
  $global:__viminal_req = $global:__viminal_req + 1
  [Console]::Write("$global:__viminal_esc]7777;$global:__viminal_nonce;edit-start;req=$global:__viminal_req;cursor=$cursor;buf=$b64$global:__viminal_bel")
  $pipe = $null; $reader = $null
  try {
    $pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', $global:__viminal_ipc, [System.IO.Pipes.PipeDirection]::In)
    $pipe.Connect(5000)
    $reader = New-Object System.IO.StreamReader($pipe, [Text.Encoding]::UTF8)
    $resp = $reader.ReadLine()
    if (-not [string]::IsNullOrEmpty($resp)) {
      $parts = $resp.Split([char[]]@(' '), 3)
      $action = $parts[0]
      if ($action -eq 'replace' -or $action -eq 'execute') {
        $newCur = 0
        if ($parts.Length -ge 2) { [void][int]::TryParse($parts[1], [ref]$newCur) }
        $newBuf = ""
        if ($parts.Length -ge 3 -and $parts[2].Length -gt 0) {
          $newBuf = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($parts[2]))
        }
        [Microsoft.PowerShell.PSConsoleReadLine]::Replace(0, $line.Length, $newBuf)
        if ($newCur -lt 0) { $newCur = 0 }
        if ($newCur -gt $newBuf.Length) { $newCur = $newBuf.Length }
        [Microsoft.PowerShell.PSConsoleReadLine]::SetCursorPosition($newCur)
        if ($action -eq 'execute') {
          [Microsoft.PowerShell.PSConsoleReadLine]::AcceptLine()
        }
      }
    }
  } catch {} finally {
    if ($null -ne $reader) { $reader.Dispose() }
    if ($null -ne $pipe) { $pipe.Dispose() }
  }
}
Import-Module PSReadLine -ErrorAction SilentlyContinue
if (Get-Module -Name PSReadLine -ErrorAction SilentlyContinue) {
  try {
    Set-PSReadLineOption -EditMode Vi -ViModeIndicator Script -ViModeChangeHandler {
      param($mode)
      [Console]::Write("$global:__viminal_esc]7777;$global:__viminal_nonce;vi-mode=$mode$global:__viminal_bel")
    } -ErrorAction SilentlyContinue
    Set-PSReadLineKeyHandler -ViMode Command -Chord 'Ctrl+Alt+F12' -ScriptBlock $global:__viminal_edit_prompt -ErrorAction SilentlyContinue
    Set-PSReadLineKeyHandler -ViMode Insert -Chord 'Ctrl+Alt+F12' -ScriptBlock $global:__viminal_edit_prompt -ErrorAction SilentlyContinue
    Set-PSReadLineKeyHandler -ViMode Command -Key 'o' -ScriptBlock {
      param($key, $arg)
      $line = $null; $cursor = $null
      [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line, [ref]$cursor)
      if ([string]::IsNullOrEmpty($line)) {
        [Microsoft.PowerShell.PSConsoleReadLine]::ViInsertMode($key, $arg)
      } else {
        [Microsoft.PowerShell.PSConsoleReadLine]::InsertLineBelow($key, $arg)
        [Microsoft.PowerShell.PSConsoleReadLine]::ViInsertMode($key, $arg)
      }
    } -ErrorAction SilentlyContinue
    Set-PSReadLineKeyHandler -ViMode Command -Key 'O' -ScriptBlock {
      param($key, $arg)
      $line = $null; $cursor = $null
      [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line, [ref]$cursor)
      if ([string]::IsNullOrEmpty($line)) {
        [Microsoft.PowerShell.PSConsoleReadLine]::ViInsertMode($key, $arg)
      } else {
        [Microsoft.PowerShell.PSConsoleReadLine]::InsertLineAbove($key, $arg)
        [Microsoft.PowerShell.PSConsoleReadLine]::ViInsertMode($key, $arg)
      }
    } -ErrorAction SilentlyContinue
  } catch {}
}
$global:__viminal_orig_prompt = $function:prompt
function global:prompt {
  $ok = $?
  $code = if ($ok) { 0 } elseif ($null -ne $global:LASTEXITCODE -and $global:LASTEXITCODE -ne 0) { $global:LASTEXITCODE } else { 1 }
  $out = ""
  if (-not $global:__viminal_first_prompt) {
    $out += "$global:__viminal_esc]133;D;$code$global:__viminal_bel"
  }
  $global:__viminal_first_prompt = $false
  $out += "$global:__viminal_esc]7;file://localhost/$($PWD.Path -replace '\\','/')$global:__viminal_bel"
  $out += "$global:__viminal_esc]133;A$global:__viminal_bel"
  $out += (& $global:__viminal_orig_prompt)
  $out += "$global:__viminal_esc]133;B$global:__viminal_bel"
  return $out
}
"#;

#[cfg(windows)]
fn encode_pwsh_utf16le_base64(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64_encode(&bytes)
}

/// Install startup hooks under a private, user-owned directory.
pub fn build_unix_shell_launch(
    program: &str,
    script_dir: &std::path::Path,
) -> Option<(Shell, Vec<(String, String)>)> {
    let name = std::path::Path::new(program).file_name()?.to_str()?;
    let dir = script_dir.to_str()?;
    let write = |name: &str, contents: &str| -> Option<()> {
        let path = script_dir.join(name);
        let parent = path.parent()?;
        std::fs::create_dir_all(parent).ok()?;
        if std::fs::read(&path).ok().as_deref() == Some(contents.as_bytes()) {
            return Some(());
        }
        // Never expose partial startup files to concurrent panes.
        let tmp = parent.join(generate_nonce());
        std::fs::write(&tmp, contents).ok()?;
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(tmp);
            return None;
        }
        Some(())
    };
    let mut args = Vec::new();
    let mut env = Vec::new();
    match name {
        "bash" => {
            write("bashrc", BASH_INIT_SCRIPT)?;
            args.extend([
                "--rcfile".into(),
                script_dir.join("bashrc").to_str()?.into(),
            ]);
        }
        "zsh" => {
            env.push(("ZDOTDIR".into(), dir.into()));
            if let Ok(orig) = std::env::var("ZDOTDIR") {
                env.push(("VIMINAL_ORIG_ZDOTDIR".into(), orig));
            }
            // Forward early startup files and carry ZDOTDIR changes through
            // to the next stage. The interactive rc restores it permanently.
            for file in [".zshenv", ".zprofile", ".zlogin"] {
                let mut shim = String::from(
                    r#"
typeset -g __viminal_dir=$ZDOTDIR
if (( ${+VIMINAL_ORIG_ZDOTDIR} )); then
  export ZDOTDIR=$VIMINAL_ORIG_ZDOTDIR
else
  unset ZDOTDIR
fi
unset VIMINAL_ORIG_ZDOTDIR
[[ -r ${ZDOTDIR-$HOME}/FILE ]] && source "${ZDOTDIR-$HOME}/FILE"
"#,
                );
                if file != ".zlogin" {
                    shim.push_str(
                        r#"
if (( ${+ZDOTDIR} )); then
  typeset -g VIMINAL_ORIG_ZDOTDIR=$ZDOTDIR
fi
export ZDOTDIR=$__viminal_dir
"#,
                    );
                }
                write(file, &shim.replace("FILE", file))?;
            }
            write(".zshrc", ZSH_INIT_SCRIPT)?;
        }
        "fish" => {
            write("fish/vendor_conf.d/viminal.fish", FISH_INIT_SCRIPT)?;
            let dirs = std::env::var("XDG_DATA_DIRS")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
            env.push(("XDG_DATA_DIRS".into(), format!("{dir}:{dirs}")));
        }
        _ => return None,
    }
    Some((Shell::new(program.into(), args), env))
}

/// Resolve the shell command + arguments, injecting native integration hooks when supported.
pub fn resolve_shell(
    explicit_program: Option<String>,
    explicit_args: Vec<String>,
    enable_integration: bool,
) -> Option<Shell> {
    if let Some(prog) = explicit_program {
        if enable_integration && explicit_args.is_empty() {
            return wrap_with_integration(prog);
        }
        return Some(Shell::new(prog, explicit_args));
    }

    #[cfg(windows)]
    {
        for candidate in ["pwsh.exe", "powershell.exe", "cmd.exe"] {
            if find_in_path(candidate) {
                if enable_integration {
                    return wrap_with_integration(candidate.to_string());
                }
                return Some(Shell::new(candidate.to_string(), Vec::new()));
            }
        }
        None
    }

    #[cfg(not(windows))]
    {
        let _ = enable_integration;
        None // alacritty_terminal::tty resolves login shell via $SHELL / getpwuid
    }
}

fn wrap_with_integration(program: String) -> Option<Shell> {
    #[cfg(windows)]
    {
        let lower = program.to_ascii_lowercase();
        if lower.ends_with("pwsh.exe")
            || lower.ends_with("powershell.exe")
            || lower == "pwsh"
            || lower == "powershell"
        {
            return Some(Shell::new(
                program,
                vec![
                    "-NoLogo".to_string(),
                    "-NoExit".to_string(),
                    "-EncodedCommand".to_string(),
                    encode_pwsh_utf16le_base64(PWSH_INIT_SCRIPT),
                ],
            ));
        }
    }
    Some(Shell::new(program, Vec::new()))
}

#[cfg(windows)]
fn find_in_path(exe: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(exe).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_launch_files_and_environment() {
        let dir = std::env::temp_dir().join(generate_nonce());
        let build = |program| build_unix_shell_launch(program, &dir).unwrap();
        assert!(build_unix_shell_launch("/bin/sh", &dir).is_none());
        let (bash, env) = build("/bin/bash");
        assert!(env.is_empty());
        assert_eq!(
            bash,
            Shell::new(
                "/bin/bash".into(),
                vec![
                    "--rcfile".into(),
                    dir.join("bashrc").to_str().unwrap().into()
                ]
            )
        );
        let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap();
        assert_eq!(read("bashrc"), BASH_INIT_SCRIPT);
        let (_, env) = build("zsh");
        assert_eq!(env[0], ("ZDOTDIR".into(), dir.to_str().unwrap().into()));
        for file in [".zshenv", ".zprofile", ".zshrc", ".zlogin"] {
            let script = read(file);
            assert!(script.contains("VIMINAL_ORIG_ZDOTDIR") && script.contains(file));
        }
        assert_eq!(build("zsh").1, env);
        let (_, env) = build("/usr/bin/fish");
        assert_eq!(env[0].0, "XDG_DATA_DIRS");
        assert!(env[0].1.starts_with(&format!("{}:", dir.display())));
        assert_eq!(read("fish/vendor_conf.d/viminal.fish"), FISH_INIT_SCRIPT);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn embedded_hooks_report_zones_cwd_and_private_mode() {
        for script in [ZSH_INIT_SCRIPT, BASH_INIT_SCRIPT, FISH_INIT_SCRIPT] {
            for marker in [
                "133;A",
                "133;B",
                "133;C",
                "133;D;",
                "7;file://localhost",
                "7777;",
                ";vi-mode=",
                "__viminal_nonce",
                "$PWD",
            ] {
                assert!(script.contains(marker), "missing {marker}");
            }
            assert!(
                script.contains("unset VIMINAL_NONCE") || script.contains("set -e VIMINAL_NONCE")
            );
        }
        let source = ZSH_INIT_SCRIPT.find("source ").unwrap();
        assert!(
            ZSH_INIT_SCRIPT
                .find("export ZDOTDIR=$VIMINAL_ORIG_ZDOTDIR")
                .unwrap()
                < source
        );
        assert!(ZSH_INIT_SCRIPT.find("unset ZDOTDIR").unwrap() < source);
        assert!(ZSH_INIT_SCRIPT.contains("add-zle-hook-widget keymap-select"));
        assert!(BASH_INIT_SCRIPT.contains("vi-cmd-mode-string"));
        assert!(FISH_INIT_SCRIPT.contains("--on-variable fish_bind_mode"));
    }

    #[cfg(windows)]
    #[test]
    fn powershell_keeps_vi_handlers_and_emits_cwd() {
        for marker in [
            "-Key 'o'",
            "-Key 'O'",
            "InsertLineBelow",
            "InsertLineAbove",
            "7;file://localhost/",
            "$PWD.Path",
        ] {
            assert!(PWSH_INIT_SCRIPT.contains(marker));
        }
    }

    #[test]
    fn base64_encodes_rfc4648_vectors() {
        use crate::prompt_bridge::base64_encode;
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }
}
