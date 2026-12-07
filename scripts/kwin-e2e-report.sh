#!/bin/sh

kwin_e2e_capture_label() {
    case "$1" in
        stdin) printf '%s' 'stdin-simulated' ;;
        input-method) printf '%s' 'input-method-v2-requested' ;;
        *) return 2 ;;
    esac
}

# An explicitly allowed Unicode limitation remains visible in the summary,
# but it does not turn a successful output suite into a failed job. Other
# unverified scenarios remain blocking.
kwin_e2e_results_acceptable() {
    [ "$1" -eq 0 ] || return 1
    [ "$2" -eq 0 ] && return 0
    [ "$4" = true ] && [ "$3" -eq 0 ]
}
