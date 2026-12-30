//! Completion scripts.
//!
//! clap generates the static part - subcommands and flags. For bash we append a
//! wrapper that fills in live entity names (apps, servers, credentials, paths,
//! groups) by calling the hidden `turnout complete` helper, and falls back to
//! clap's own function everywhere else. Other shells get the static script
//! unchanged.

use anyhow::Result;
use clap::CommandFactory;
use clap_complete::Shell;

use crate::cli::Cli;

pub fn run(shell: Shell) -> Result<()> {
    let mut command = Cli::command();
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut command, "turnout", &mut script);
    print!("{}", String::from_utf8_lossy(&script));
    if shell == Shell::Bash {
        print!("{BASH_DYNAMIC}");
    }
    Ok(())
}

/// Wraps clap's `_turnout` so a positional name completes to what actually
/// exists in the catalogs. Keyed off the command words typed so far; anything
/// not listed here falls through to the generated completion untouched.
const BASH_DYNAMIC: &str = r#"
# --- turnout: dynamic entity names -------------------------------------------
_turnout_names() {
    turnout complete "$1" 2>/dev/null
}

_turnout_dynamic() {
    local cur prev words cword
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"

    # Flags keep clap's own completion; only bare positionals are ours.
    if [[ "${cur}" == -* ]]; then
        _turnout "$@"
        return
    fi

    local kind="" extra=""

    # bash breaks words at `@`, so `front@st` arrives as three: complete what
    # follows the `@` from the names that begin with what precedes it.
    # A lone `@` is itself the word being completed, and is put back with it.
    if [[ "${COMP_WORDS[1]}" =~ ^(deploy|consist|watch|rollback|restore|backup|open|history|ssh|exec)$ ]]; then
        local before="" at=""
        if [[ "${cur}" == "@" ]]; then before="${prev}"; at="@"; cur="@"
        elif [[ "${prev}" == "@" && ${COMP_CWORD} -ge 3 ]]; then before="${COMP_WORDS[COMP_CWORD-2]}"; fi
        if [[ -n "${before}" ]]; then
            COMPREPLY=( $(compgen -W "$( { _turnout_names consists; _turnout_names profiles; } | sed -n "s/^${before}@/${at}/p")" -- "${cur}") )
            return 0
        fi
    fi

    case "${COMP_WORDS[1]}" in
        use)
            # `use TARGET SERVER`: first word is an app or a group, second a server.
            if [[ ${COMP_CWORD} -eq 2 ]]; then kind="bindable"; else kind="servers"; fi
            ;;
        up|down)
            # A group, or an app alone.
            [[ ${COMP_CWORD} -eq 2 ]] && kind="bindable"
            ;;
        dev|build|test|lint|deploy-setup)
            [[ ${COMP_CWORD} -eq 2 ]] && kind="apps"
            ;;
        open)
            # A target's stand, or an app behind the front door.
            [[ ${COMP_CWORD} -eq 2 ]] && kind="openable"
            ;;
        logs|stop)
            # `logs|stop [APP] [COMMAND]`: an app (or `gateway`), then one of its commands;
            # `logs|stop tunnel NAME`: a tunnel.
            if [[ ${COMP_CWORD} -eq 2 ]]; then kind="apps"; extra="gateway tunnel"
            elif [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" == "tunnel" ]]; then kind="tunnels"
            elif [[ ${COMP_CWORD} -eq 3 ]]; then kind="commands"; fi
            ;;
        deploy)
            # Named deploy targets - as many as the deploy goes to - or apps.
            [[ ${COMP_CWORD} -ge 2 ]] && kind="targets"
            ;;
        consist)
            # A group and the profile it goes to.
            [[ ${COMP_CWORD} -eq 2 ]] && kind="consists"
            ;;
        restore|rollback|watch)
            # A named deploy target, or an app to use its target on the bound server.
            [[ ${COMP_CWORD} -eq 2 ]] && kind="targets"
            ;;
        backup)
            # `backup [TARGET]`, or `backup prune [TARGET]`.
            if [[ ${COMP_CWORD} -eq 2 ]]; then kind="targets"; extra="prune"
            elif [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" == "prune" ]]; then kind="targets"; fi
            ;;
        history)
            # The deploys of a target or an app.
            [[ ${COMP_CWORD} -eq 2 ]] && kind="openable"
            ;;
        run)
            # `run COMMAND [APP]`
            if [[ ${COMP_CWORD} -eq 2 ]]; then kind="commands"; elif [[ ${COMP_CWORD} -eq 3 ]]; then kind="apps"; fi
            ;;
        app)
            if [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" =~ ^(show|edit|remove)$ ]]; then kind="apps"
            elif [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" == "templates" ]]; then kind="templates"; fi
            ;;
        server)
            [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" =~ ^(show|edit|remove)$ ]] && kind="servers"
            ;;
        group)
            [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" =~ ^(show|edit|remove)$ ]] && kind="groups"
            ;;
        credential|cred)
            [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" =~ ^(show|edit|remove)$ ]] && kind="credentials"
            ;;
        path)
            [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" =~ ^(show|edit|remove)$ ]] && kind="paths"
            ;;
        target)
            [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" =~ ^(show|edit|rename|remove)$ ]] && kind="targets"
            ;;
        pass)
            # `pass` works on credentials since the v0.9.0 split; `list` takes no name.
            [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" =~ ^(set|copy|remove)$ ]] && kind="credentials"
            ;;
        key)
            # `key setup|check [SERVER]`, `key rotate [CREDENTIAL]`.
            if [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" =~ ^(setup|check)$ ]]; then kind="servers"
            elif [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" == "rotate" ]]; then kind="credentials"; fi
            ;;
        cookie)
            # `cookie set|clear [APP]`; `list` takes no name.
            [[ ${COMP_CWORD} -eq 3 && "${COMP_WORDS[2]}" =~ ^(set|clear)$ ]] && kind="apps"
            ;;
        tunnel)
            # `tunnel SERVER PORTS` (NAME@SERVER too), `tunnel list`, `tunnel stop [NAME]...`.
            if [[ ${COMP_CWORD} -eq 2 ]]; then kind="servers"; extra="list stop"
            elif [[ ${COMP_CWORD} -ge 3 && "${COMP_WORDS[2]}" == "stop" ]]; then kind="tunnels"; fi
            ;;
    esac

    # Values for the flags that name an entity.
    case "${prev}" in
        --server|--add-server|--rm-server) kind="servers" ;;
        --app|--add-app|--rm-app) kind="apps" ;;
        --credential) kind="credentials" ;;
        --path) kind="paths" ;;
        --type|--build-type) kind="builds" ;;
        --template) kind="templates" ;;
        --group) kind="consists" ;;
    esac

    if [[ -n "${kind}" ]]; then
        COMPREPLY=( $(compgen -W "${extra} $(_turnout_names "${kind}")" -- "${cur}") )
        return 0
    fi
    _turnout "$@"
}

# Registered for the `tn` alias too - the word positions are the same either way.
if [[ "${BASH_VERSINFO[0]}" -eq 4 && "${BASH_VERSINFO[1]}" -ge 4 || "${BASH_VERSINFO[0]}" -gt 4 ]]; then
    complete -F _turnout_dynamic -o nosort -o bashdefault -o default turnout tn
else
    complete -F _turnout_dynamic -o bashdefault -o default turnout tn
fi
"#;
