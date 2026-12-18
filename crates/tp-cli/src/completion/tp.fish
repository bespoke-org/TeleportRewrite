function __tp_complete
    printf '%s\0' (commandline -opc) "$(commandline -ct | string unescape)" | command tp completion candidates 2>/dev/null
end
complete -c tp -f -a '(__tp_complete)'
