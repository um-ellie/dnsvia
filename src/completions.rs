//! Shell completion scripts, printed on demand so installing
//! dnsvia adds no extra files. Profile names complete dynamically
//! via `dnsvia list --names`.
//!
//! ```text
//! dnsvia completions bash > ~/.local/share/bash-completion/completions/dnsvia
//! dnsvia completions zsh  > ~/.zfunc/_dnsvia
//! dnsvia completions fish > ~/.config/fish/completions/dnsvia.fish
//! ```

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }

    pub fn script(self) -> &'static str {
        match self {
            Self::Bash => BASH,
            Self::Zsh => ZSH,
            Self::Fish => FISH,
        }
    }
}

#[cfg(test)]
const COMMANDS: &str =
    "list status doctor show test add remove on set off install uninstall completions man help version";

const BASH: &str = r#"# dnsvia bash completion
_dnsvia() {
    local cur prev
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"
    case "$prev" in
        on|show|remove|test)
            COMPREPLY=( $(compgen -W "$(dnsvia list --names 2>/dev/null)" -- "$cur") )
            return
            ;;
        completions)
            COMPREPLY=( $(compgen -W "bash zsh fish" -- "$cur") )
            return
            ;;
        off)
            COMPREPLY=( $(compgen -W "--force --dry-run" -- "$cur") )
            return
            ;;
        uninstall)
            COMPREPLY=( $(compgen -W "--purge --force --dry-run" -- "$cur") )
            return
            ;;
    esac
    if [[ "$cur" == -* ]]; then
        COMPREPLY=( $(compgen -W "--dry-run --json --help --version" -- "$cur") )
        return
    fi
    COMPREPLY=( $(compgen -W "list status doctor show test add remove on set off install uninstall completions man help version" -- "$cur") )
}
complete -F _dnsvia dnsvia
"#;

const ZSH: &str = r#"#compdef dnsvia
# dnsvia zsh completion
_dnsvia() {
    local -a commands profiles
    commands=(
        'list:show saved profiles'
        'status:show backend and servers in effect'
        'doctor:diagnose what manages DNS here'
        'show:show one profile'
        'test:ask servers a real DNS question'
        'add:save or update a profile'
        'remove:delete a profile'
        'on:activate a profile'
        'set:activate servers without saving'
        'off:back to system DNS'
        'install:install the binary to /usr/local/bin'
        'uninstall:remove the binary'
        'completions:print a shell completion script'
        'man:print the man page (roff)'
        'help:show help'
        'version:show version'
    )
    profiles=(${(f)"$(dnsvia list --names 2>/dev/null)"})
    _arguments -C \
        '1:command:->command' \
        '*::arg:->args' \
        '--dry-run[preview without changing anything]' \
        '--json[machine-readable output]' \
        '--help[show help]' \
        '--version[show version]'
    case $state in
        command) _describe 'command' commands ;;
        args)
            case $words[2] in
                on|show|remove|test) _describe 'profile' profiles ;;
                completions) _values 'shell' bash zsh fish ;;
                off) _values 'option' --force --dry-run ;;
                uninstall) _values 'option' --purge --force --dry-run ;;
            esac
            ;;
    esac
}
_dnsvia "$@"
"#;

const FISH: &str = r#"# dnsvia fish completion
complete -c dnsvia -f
complete -c dnsvia -n '__fish_use_subcommand' -a list -d 'show saved profiles'
complete -c dnsvia -n '__fish_use_subcommand' -a status -d 'show backend and servers in effect'
complete -c dnsvia -n '__fish_use_subcommand' -a doctor -d 'diagnose what manages DNS here'
complete -c dnsvia -n '__fish_use_subcommand' -a show -d 'show one profile'
complete -c dnsvia -n '__fish_use_subcommand' -a test -d 'ask servers a real DNS question'
complete -c dnsvia -n '__fish_use_subcommand' -a add -d 'save or update a profile'
complete -c dnsvia -n '__fish_use_subcommand' -a remove -d 'delete a profile'
complete -c dnsvia -n '__fish_use_subcommand' -a on -d 'activate a profile'
complete -c dnsvia -n '__fish_use_subcommand' -a set -d 'activate servers without saving'
complete -c dnsvia -n '__fish_use_subcommand' -a off -d 'back to system DNS'
complete -c dnsvia -n '__fish_use_subcommand' -a install -d 'install the binary'
complete -c dnsvia -n '__fish_use_subcommand' -a uninstall -d 'remove the binary'
complete -c dnsvia -n '__fish_use_subcommand' -a completions -d 'print a shell completion script'
complete -c dnsvia -n '__fish_use_subcommand' -a man -d 'print the man page'
complete -c dnsvia -n '__fish_seen_subcommand_from on show remove test' -a '(dnsvia list --names 2>/dev/null)'
complete -c dnsvia -n '__fish_seen_subcommand_from completions' -a 'bash zsh fish'
complete -c dnsvia -n '__fish_seen_subcommand_from off' -l force -d 'reset even if DNS changed outside dnsvia'
complete -c dnsvia -n '__fish_seen_subcommand_from uninstall' -l purge -d 'also delete saved profiles'
complete -c dnsvia -l dry-run -d 'preview without changing anything'
complete -c dnsvia -n '__fish_seen_subcommand_from status list doctor' -l json -d 'machine-readable output'
complete -c dnsvia -l help -d 'show help'
complete -c dnsvia -l version -d 'show version'
"#;

pub const MAN_PAGE: &str = include_str!("../dnsvia.1");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_cover_commands_and_profiles() {
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
            let script = shell.script();
            for command in COMMANDS.split_whitespace() {
                assert!(script.contains(command), "{shell:?} missing {command}");
            }
            assert!(
                script.contains("list --names"),
                "{shell:?} missing profiles"
            );
        }
        assert!(Shell::parse("powershell").is_none());
    }

    #[test]
    fn man_page_has_core_sections() {
        for section in [".SH NAME", ".SH SYNOPSIS", ".SH COMMANDS", ".SH FILES"] {
            assert!(MAN_PAGE.contains(section), "missing {section}");
        }
    }
}
