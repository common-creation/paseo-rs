//! How a terminal profile takes a prompt (upstream `terminal-profiles.ts`).
use crate::terminal::Profile;

/// Marks where a typed prompt goes in a profile's command or arguments.
pub(crate) const PROMPT_SENTINEL: &str = "{{{prompt}}}";

/// Whether what is typed goes to the profile's program.
pub(crate) fn takes_prompt(profile: &Profile) -> bool {
    let mut parts = std::iter::once(&profile.command).chain(&profile.args);
    parts.any(|part| part.contains(PROMPT_SENTINEL))
}

/// An argument that only carries a prompt, which goes away with it.
fn is_prompt_only(arg: &str) -> bool {
    arg == PROMPT_SENTINEL
        || arg
            .find('=')
            .is_some_and(|at| at > 0 && &arg[at + 1..] == PROMPT_SENTINEL)
}

/// What a profile spawns for `prompt` (upstream `substitutePrompt`): without one, prompt-only
/// arguments are dropped and the sentinel elsewhere becomes empty.
pub(crate) fn resolve(profile: &Profile, prompt: &str) -> (String, Vec<String>) {
    (
        profile.command.replace(PROMPT_SENTINEL, prompt),
        profile
            .args
            .iter()
            .filter(|arg| !(prompt.is_empty() && is_prompt_only(arg)))
            .map(|arg| arg.replace(PROMPT_SENTINEL, prompt))
            .collect(),
    )
}

/// The command line to show for a profile that is started with `prompt`.
pub(crate) fn command_line(profile: &Profile, prompt: &str) -> String {
    let (command, args) = resolve(profile, prompt);
    std::iter::once(command)
        .chain(args)
        .collect::<Vec<_>>()
        .join(" ")
}

/// A program's name without its directory and extension.
fn base_name(command: &str) -> String {
    let base = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let base = base.to_lowercase();
    match base.find('.') {
        Some(dot) if dot > 0 => base[..dot].to_owned(),
        _ => base,
    }
}

/// The provider whose icon stands for a profile: its own, else that of a known program.
pub(crate) fn icon_key(profile: &Profile) -> Option<String> {
    profile.icon.clone().or_else(|| {
        let name = match base_name(&profile.command).as_str() {
            "cursor-agent" => "cursor".to_owned(),
            name => name.to_owned(),
        };
        crate::plugin_icons::has_agent_provider_icon(&name).then_some(name)
    })
}

/// The prompt argument of a program that the built-in profiles start, and its options that take
/// the next argument as their value.
fn known_program(name: &str) -> Option<(String, &'static [&'static str])> {
    Some(match name {
        "claude" => (
            PROMPT_SENTINEL.to_owned(),
            &[
                "--add-dir",
                "--agent",
                "--agents",
                "--allowed-tools",
                "--allowedTools",
                "--append-system-prompt",
                "--betas",
                "--debug-file",
                "--disallowed-tools",
                "--disallowedTools",
                "--effort",
                "--fallback-model",
                "--file",
                "--input-format",
                "--json-schema",
                "--max-budget-usd",
                "--mcp-config",
                "--model",
                "--name",
                "--output-format",
                "--permission-mode",
                "--plugin-dir",
                "--plugin-url",
                "--remote-control-session-name-prefix",
                "--settings",
                "--system-prompt",
                "--system-prompt-file",
                "--tools",
                "-n",
            ],
        ),
        "codex" => (
            PROMPT_SENTINEL.to_owned(),
            &[
                "--add-dir",
                "--ask-for-approval",
                "--cd",
                "--config",
                "--disable",
                "--enable",
                "--image",
                "--local-provider",
                "--model",
                "--profile",
                "--remote",
                "--remote-auth-token-env",
                "--sandbox",
                "-C",
                "-a",
                "-c",
                "-i",
                "-m",
                "-p",
                "-s",
            ],
        ),
        "opencode" => (
            format!("--prompt={PROMPT_SENTINEL}"),
            &[
                "--agent",
                "--cors",
                "--hostname",
                "--log-level",
                "--mdns-domain",
                "--model",
                "--port",
                "--prompt",
                "--replay-limit",
                "--session",
                "-m",
                "-s",
            ],
        ),
        "pi" => (
            PROMPT_SENTINEL.to_owned(),
            &[
                "--api-key",
                "--append-system-prompt",
                "--exclude-tools",
                "--export",
                "--extension",
                "--fork",
                "--mode",
                "--model",
                "--models",
                "--name",
                "--prompt-template",
                "--provider",
                "--session",
                "--session-dir",
                "--session-id",
                "--skill",
                "--system-prompt",
                "--theme",
                "--thinking",
                "--tools",
                "-e",
                "-n",
                "-t",
                "-xt",
            ],
        ),
        _ => return None,
    })
}

/// Whether an argument stands on its own: a subcommand, or a prompt that is already there.
fn has_positional(args: &[String], with_values: &[&str]) -> bool {
    let mut value_next = false;
    for arg in args {
        if std::mem::take(&mut value_next) {
            continue;
        }
        if arg == "--" || !arg.starts_with('-') {
            return true;
        }
        value_next = !arg.contains('=') && with_values.contains(&arg.as_str());
    }
    false
}

/// Lets a profile saved before prompts existed take one, when it plainly starts one of the
/// built-in agents (upstream `adoptPromptSentinel`). The saved profile stays as it is.
pub(crate) fn adopt_prompt(mut profile: Profile) -> Profile {
    if !takes_prompt(&profile)
        && let Some((prompt, with_values)) = known_program(&base_name(&profile.command))
        && !has_positional(&profile.args, with_values)
    {
        profile.args.push(prompt);
    }
    profile
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(command: &str, args: &[&str]) -> Profile {
        Profile {
            id: "x".into(),
            name: "X".into(),
            command: command.into(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            icon: None,
        }
    }

    #[test]
    fn a_prompt_replaces_the_sentinel_or_takes_its_argument_along() {
        let custom = profile("run", &["-n", "say {{{prompt}}}", "--prompt={{{prompt}}}"]);
        assert!(takes_prompt(&custom));
        assert_eq!(command_line(&custom, "hi"), "run -n say hi --prompt=hi");
        assert_eq!(command_line(&custom, ""), "run -n say ");
        assert!(!takes_prompt(&profile("htop", &[])));
    }

    #[test]
    fn saved_agent_profiles_adopt_the_prompt() {
        let args = |command, args: &[&str]| adopt_prompt(profile(command, args)).args;
        assert_eq!(
            args("/usr/local/bin/codex", &["--yolo"]),
            ["--yolo", PROMPT_SENTINEL]
        );
        assert_eq!(
            args("codex.cmd", &["--model", "gpt"]),
            ["--model", "gpt", PROMPT_SENTINEL]
        );
        assert_eq!(args("opencode", &[]), ["--prompt={{{prompt}}}"]);
        // A subcommand, a prompt that is there, and another program stay as they are.
        assert_eq!(
            args("codex", &["--profile", "work", "login"]),
            ["--profile", "work", "login"]
        );
        assert_eq!(args("claude", &["{{{prompt}}}"]), [PROMPT_SENTINEL]);
        assert!(args("htop", &[]).is_empty());
    }

    #[test]
    fn the_icon_is_the_profiles_own_or_the_programs() {
        assert_eq!(icon_key(&profile("/bin/Codex.exe", &[])).unwrap(), "codex");
        assert_eq!(icon_key(&profile("htop", &[])), None);
        let own = Profile {
            icon: Some("claude".into()),
            ..profile("htop", &[])
        };
        assert_eq!(icon_key(&own).unwrap(), "claude");
    }
}
