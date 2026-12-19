#compdef tp

_tp() {
    local -a matches
    matches=("${(@f)$(printf '%s\0' "${(@Q)words[1,CURRENT-1]}" "${(Q)PREFIX}" | command tp completion candidates 2>/dev/null)}")
    [[ -n $matches[1] ]] && compadd -- "${matches[@]}"
}

if [[ $funcstack[1] == _tp ]]; then
    _tp "$@"
else
    compdef _tp tp
fi
