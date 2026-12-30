_converto() {
    local i cur prev opts cmd
    COMPREPLY=()
    if [[ "${BASH_VERSINFO[0]}" -ge 4 ]]; then
        cur="$2"
    else
        cur="${COMP_WORDS[COMP_CWORD]}"
    fi
    prev="$3"
    cmd=""
    opts=""

    for i in "${COMP_WORDS[@]:0:COMP_CWORD}"
    do
        case "${cmd},${i}" in
            ",$1")
                cmd="converto"
                ;;
            *)
                ;;
        esac
    done

    case "${cmd}" in
        converto)
            opts="-h -V --cloud --dry-run --images --misnamed --mode --no-subfolders --only --originals --tiffs-and-bmps --videos --help --version"
            if [[ ${cur} == -* || ${COMP_CWORD} -eq 1 ]] ; then
                COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
                return 0
            fi
            case "${prev}" in
                --cloud)
                    COMPREPLY=($(compgen -W "download leave" -- "${cur}"))
                    return 0
                    ;;
                --images)
                    COMPREPLY=($(compgen -W "jxl jxl-lossless webp" -- "${cur}"))
                    return 0
                    ;;
                --misnamed)
                    COMPREPLY=($(compgen -W "leave rename" -- "${cur}"))
                    return 0
                    ;;
                --mode)
                    COMPREPLY=($(compgen -W "fast gentle" -- "${cur}"))
                    return 0
                    ;;
                --only)
                    COMPREPLY=($(compgen -W "images videos" -- "${cur}"))
                    return 0
                    ;;
                --originals)
                    COMPREPLY=($(compgen -W "delete keep trash" -- "${cur}"))
                    return 0
                    ;;
                --tiffs-and-bmps)
                    COMPREPLY=($(compgen -W "jxl jxl-lossless webp" -- "${cur}"))
                    return 0
                    ;;
                --videos)
                    COMPREPLY=($(compgen -W "av1 h265" -- "${cur}"))
                    return 0
                    ;;
                *)
                    COMPREPLY=()
                    ;;
            esac
            COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
            return 0
            ;;
    esac
}

if [[ "${BASH_VERSINFO[0]}" -eq 4 && "${BASH_VERSINFO[1]}" -ge 4 || "${BASH_VERSINFO[0]}" -gt 4 ]]; then
    complete -F _converto -o nosort -o bashdefault -o default converto
else
    complete -F _converto -o bashdefault -o default converto
fi
