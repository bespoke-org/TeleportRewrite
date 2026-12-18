_tp() {
    local value quoted word i quote
    local -a words=()
    for ((i=0; i<=COMP_CWORD; i++)); do
        word=${COMP_WORDS[i]}
        # Newer Bash splits --option=value into three words.
        if [[ $word == = && ${COMP_WORDS[i-1]} == --* ]]; then
            ((i < COMP_CWORD)) && continue
            word=
        fi
        quote=
        case $word in
            \'*|\"*) quote=${word:0:1}; word=${word:1}; word=${word%"$quote"} ;;
        esac
        words+=("${word//\\ / }")
    done
    COMPREPLY=()
    while IFS= read -r value; do
        # Readline replaces only the part after a word break.
        if [[ $word == --*=* && $COMP_WORDBREAKS == *=* ]]; then
            value=${value#*=}
        fi
        # Preserve the current quoting context without evaluating provider text.
        case $quote in
            \') quoted=${value//\'/\'\\\'\'} ;;
            \")
                quoted=${value//\\/\\\\}
                quoted=${quoted//\"/\\\"}
                quoted=${quoted//\$/\\\$}
                quoted=${quoted//\`/\\\`}
                quoted=${quoted//\!/\"\\\!\"}
                ;;
            *) printf -v quoted '%q' "$value" ;;
        esac
        COMPREPLY+=("$quoted$quote")
    done < <(printf '%s\0' "${words[@]}" | command tp completion candidates 2>/dev/null)
}
complete -F _tp tp
