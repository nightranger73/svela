# Fish completion for sv (Svela side preview)

complete -c sv -n 'not __fish_seen_argument -s c -l close -s h -l help' -s w -l watch -d 'Auto-reload preview when file changes'
complete -c sv -n 'not __fish_seen_argument -s c -l close -s h -l help -s w -l watch' -s c -l close -d 'Close the sv side preview panel'
complete -c sv -n 'not __fish_seen_argument -s c -l close -s h -l help -s w -l watch' -s h -l help  -d 'Show sv usage help'
complete -c sv -n '__fish_seen_argument -s c -l close -s h -l help' -f
