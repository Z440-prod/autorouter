_autorouter_complete() {
 local current="${COMP_WORDS[COMP_CWORD]}"
 COMPREPLY=($(compgen -W 'run providers connect disconnect status doctor handoff control fusion-history resume fork exec review login logout mcp plugin models routing code-mode capabilities memory graph knowledge learning security progress speed --mode --provider --collaborate --resume --plan-only --help --model --profile --sandbox --cd --image --no-alt-screen' -- "$current"))
}
complete -F _autorouter_complete autorouter
