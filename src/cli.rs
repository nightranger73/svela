use anyhow::{bail, Result};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Run(CliLaunchOptions),
    PrintAndExit(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliLaunchOptions {
    pub working_dir: Option<PathBuf>,
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub command: Option<Vec<String>>,
}

pub fn parse_cli_args<I, S>(args: I) -> Result<CliAction>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut iter = args.into_iter().map(Into::into);
    // Skip argv[0]
    let _bin = iter.next();

    let mut opts = CliLaunchOptions::default();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                return Ok(CliAction::PrintAndExit(help_text()));
            }
            "-V" | "--version" => {
                return Ok(CliAction::PrintAndExit(format!(
                    "svela {}\n",
                    env!("CARGO_PKG_VERSION")
                )));
            }
            "--init" => {
                let Some(shell) = iter.next() else {
                    bail!("--init requires a shell name: zsh, bash, or fish");
                };
                return Ok(CliAction::PrintAndExit(shell_init_script(&shell)?));
            }
            "-d" | "--working-directory" => {
                let Some(dir) = iter.next() else {
                    bail!("{arg} requires a directory path");
                };
                opts.working_dir = Some(PathBuf::from(dir));
            }
            "-t" | "--title" => {
                let Some(title) = iter.next() else {
                    bail!("{arg} requires a window title");
                };
                opts.title = Some(title);
            }
            "--class" | "--app-id" => {
                let Some(id) = iter.next() else {
                    bail!("{arg} requires a class / app_id value");
                };
                if id.trim().is_empty() {
                    bail!("{arg} value cannot be empty");
                }
                opts.app_id = Some(id);
            }
            "-e" | "--exec" | "--" => {
                let rest: Vec<String> = iter.collect();
                if rest.is_empty() {
                    bail!("{arg} requires a command to execute");
                }
                opts.command = Some(rest);
                break;
            }
            _ => {
                if let Some(val) = arg.strip_prefix("--init=") {
                    return Ok(CliAction::PrintAndExit(shell_init_script(val)?));
                }
                if let Some(val) = arg.strip_prefix("--working-directory=") {
                    opts.working_dir = Some(PathBuf::from(val));
                    continue;
                }
                if let Some(val) = arg.strip_prefix("--title=") {
                    opts.title = Some(val.to_string());
                    continue;
                }
                if let Some(val) = arg
                    .strip_prefix("--class=")
                    .or_else(|| arg.strip_prefix("--app-id="))
                {
                    if val.trim().is_empty() {
                        bail!("--class / --app-id value cannot be empty");
                    }
                    opts.app_id = Some(val.to_string());
                    continue;
                }
                bail!("Unknown option '{arg}'. Run `svela --help` for usage.");
            }
        }
    }

    Ok(CliAction::Run(opts))
}

fn help_text() -> String {
    format!(
        "svela {} — Minimal Linux terminal in Rust with Kitty graphics & sv preview\n\n\
         USAGE:\n\
         \x20 svela [OPTIONS] [-e <COMMAND> [ARGS...]]\n\
         \x20 svela --init <zsh|bash|fish>\n\n\
         OPTIONS:\n\
         \x20 -d, --working-directory <DIR>  Start shell or command in DIR\n\
         \x20 -t, --title <TITLE>            Override initial window title\n\
         \x20     --class, --app-id <ID>     Set Wayland app_id & X11 WM_CLASS (default: svela)\n\
         \x20 -e, --exec <CMD> [ARGS...]     Execute CMD instead of the default login shell\n\
         \x20     --init <zsh|bash|fish>     Print shell integration script (OSC 7 CWD + OSC 133 prompts)\n\
         \x20 -V, --version                  Print version and exit\n\
         \x20 -h, --help                     Print this help message and exit\n",
        env!("CARGO_PKG_VERSION")
    )
}

pub fn shell_init_script(shell: &str) -> Result<String> {
    match shell.trim().to_ascii_lowercase().as_str() {
        "zsh" => Ok(ZSH_INIT.to_string()),
        "bash" => Ok(BASH_INIT.to_string()),
        "fish" => Ok(FISH_INIT.to_string()),
        other => bail!("Unsupported shell '{other}'. Expected one of: zsh, bash, fish"),
    }
}

const ZSH_INIT: &str = r#"# Svela shell integration for Zsh (OSC 7 CWD + OSC 133 prompt/command hooks)
# Add to ~/.zshrc:  eval "$(svela --init zsh)"
if [[ -n "${SVELA_TERM:-}" && -z "${SVELA_SHELL_INTEGRATION:-}" ]]; then
  export SVELA_SHELL_INTEGRATION=1
  __svela_cmd_active=0

  __svela_osc7() {
    local host="${HOST:-localhost}"
    local pwd_enc="${PWD//%/%25}"
    pwd_enc="${pwd_enc// /%20}"
    pwd_enc="${pwd_enc//#/%23}"
    printf '\033]7;file://%s%s\007' "$host" "$pwd_enc"
  }

  __svela_precmd() {
    local last_status=$?
    if (( __svela_cmd_active )); then
      printf '\033]133;D;%d\007' "$last_status"
      __svela_cmd_active=0
    fi
    __svela_osc7
    printf '\033]133;A\007'
  }

  __svela_preexec() {
    __svela_cmd_active=1
    printf '\033]133;C\007'
  }

  autoload -Uz add-zsh-hook
  add-zsh-hook precmd __svela_precmd
  add-zsh-hook preexec __svela_preexec
fi
"#;

const BASH_INIT: &str = r#"# Svela shell integration for Bash (OSC 7 CWD + OSC 133 prompt/command hooks)
# Add to ~/.bashrc:  eval "$(svela --init bash)"
if [[ -n "${SVELA_TERM:-}" && -z "${SVELA_SHELL_INTEGRATION:-}" ]]; then
  export SVELA_SHELL_INTEGRATION=1
  __svela_in_cmd=0

  __svela_osc7() {
    local host="${HOSTNAME:-localhost}"
    local pwd_enc="${PWD//%/%25}"
    pwd_enc="${pwd_enc// /%20}"
    pwd_enc="${pwd_enc//#/%23}"
    printf '\033]7;file://%s%s\007' "$host" "$pwd_enc"
  }

  __svela_preexec() {
    [[ -n "${COMP_LINE:-}" ]] && return
    [[ "$BASH_COMMAND" == "__svela_precmd"* ]] && return
    if (( ! __svela_in_cmd )); then
      __svela_in_cmd=1
      printf '\033]133;C\007'
    fi
  }

  __svela_precmd() {
    local last_status=$?
    if (( __svela_in_cmd )); then
      printf '\033]133;D;%d\007' "$last_status"
      __svela_in_cmd=0
    fi
    __svela_osc7
    printf '\033]133;A\007'
  }

  trap '__svela_preexec' DEBUG
  if [[ -n "${PROMPT_COMMAND:-}" ]]; then
    PROMPT_COMMAND="__svela_precmd;${PROMPT_COMMAND}"
  else
    PROMPT_COMMAND="__svela_precmd"
  fi
fi
"#;

const FISH_INIT: &str = r#"# Svela shell integration for Fish (OSC 7 CWD + OSC 133 prompt/command hooks)
# Add to ~/.config/fish/config.fish:  svela --init fish | source
if set -q SVELA_TERM; and not set -q SVELA_SHELL_INTEGRATION
    set -gx SVELA_SHELL_INTEGRATION 1

    function __svela_osc7 --on-variable PWD
        set -l encoded (string escape --style=url -- "$PWD" | string replace -a '%2F' '/')
        printf '\033]7;file://%s%s\007' (hostname) "$encoded"
    end

    function __svela_prompt --on-event fish_prompt
        __svela_osc7
        printf '\033]133;A\007'
    end

    function __svela_preexec --on-event fish_preexec
        printf '\033]133;C\007'
    end

    function __svela_postexec --on-event fish_postexec
        printf '\033]133;D;%d\007' $status
    end
end
"#;

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn parses_launch_flags_and_exec_command() {
        let act = parse_cli_args([
            "svela",
            "-d",
            "/tmp",
            "--title=Build",
            "--class",
            "svela-float",
            "-e",
            "htop",
            "-d",
            "10",
        ])
        .unwrap();
        assert_eq!(
            act,
            CliAction::Run(CliLaunchOptions {
                working_dir: Some(PathBuf::from("/tmp")),
                title: Some("Build".into()),
                app_id: Some("svela-float".into()),
                command: Some(vec!["htop".into(), "-d".into(), "10".into()]),
            })
        );
    }

    #[test]
    fn generates_shell_integration_for_zsh_bash_fish() {
        for sh in ["zsh", "bash", "fish"] {
            let act = parse_cli_args(["svela", "--init", sh]).unwrap();
            match act {
                CliAction::PrintAndExit(script) => {
                    assert!(script.contains("133;A"));
                    assert!(script.contains("133;C"));
                    assert!(script.contains("133;D"));
                    assert!(script.contains("]7;file://"));
                }
                _ => panic!("expected PrintAndExit for --init {sh}"),
            }
        }
        assert!(parse_cli_args(["svela", "--init", "tcsh"]).is_err());
    }
}
