# Bash completion for sv (Svela side preview)

_sv_completions() {
  local cur
  cur="${COMP_WORDS[COMP_CWORD]}"

  if [[ "$cur" == -* ]]; then
    COMPREPLY=( $(compgen -W "-w --watch -c --close -h --help" -- "$cur") )
    return 0
  fi

  if declare -F _filedir >/dev/null 2>&1; then
    _filedir
  else
    compopt -o filenames -o plusdirs 2>/dev/null
    COMPREPLY=( $(compgen -f -- "$cur") )
  fi
}

complete -o filenames -F _sv_completions sv
