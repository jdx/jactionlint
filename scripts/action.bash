#!/bin/bash

# Runs arbitre for action.yml. Everything arrives through ARBITRE_* environment variables, so no input is
# ever interpolated into a script.

set -e -o pipefail

cd "${ARBITRE_WORKING_DIRECTORY:-.}"

# The inputs are split into words but never expanded further: no globbing, no quote removal.
set -f
read -r -a extra <<< "${ARBITRE_ARGS:-}"
read -r -a files <<< "${ARBITRE_FILES:-}"
set +f

args=()
[ -n "${ARBITRE_PROFILE:-}" ] && args+=("--profile=${ARBITRE_PROFILE}")
[ -n "${ARBITRE_CONFIG_FILE:-}" ] && args+=("--config-file=${ARBITRE_CONFIG_FILE}")
[ -n "${ARBITRE_MIN_SEVERITY:-}" ] && args+=("--min-severity=${ARBITRE_MIN_SEVERITY}")
[ "${ARBITRE_STRICT_EXIT:-}" = "true" ] && args+=(--strict-exit)

case "${ARBITRE_ONLINE:-}" in
    "") ;;
    false) args+=(--no-online) ;;
    true) args+=(--online) ;;
    *) args+=("--online=${ARBITRE_ONLINE}") ;;
esac
if [ "${ARBITRE_ONLINE:-}" = "false" ]; then
    # The network is never used, so the token has no business in the environment of arbitre
    unset ARBITRE_TOKEN
else
    # Also when "online" is empty: the config file may enable the online checks, and then they need the token
    args+=(--online-token-env=ARBITRE_TOKEN)
fi

sarif=""
if [ "${ARBITRE_ADVANCED_SECURITY:-}" = "true" ]; then
    sarif="${RUNNER_TEMP}/arbitre.sarif"
    args+=(--format=sarif --no-color)
elif [ "${ARBITRE_ANNOTATIONS:-}" = "true" ]; then
    args+=(--format=github)
elif [ "${ARBITRE_COLOR:-}" = "true" ]; then
    args+=(--color=always)
else
    args+=(--color=never)
fi

command=("${ARBITRE_EXECUTABLE}" "${args[@]}" "${extra[@]}")
if [ "${#files[@]}" -gt 0 ]; then
    command+=(-- "${files[@]}")
fi

if [ -z "${sarif}" ]; then
    exec "${command[@]}"
fi

# Exit status 1 means findings and is no reason to skip the upload. Any other failure leaves no usable file behind
status=0
"${command[@]}" > "${sarif}" || status=$?
echo "exit-code=${status}" >> "${GITHUB_OUTPUT}"
if [ "${status}" -le 1 ]; then
    echo "sarif-file=${sarif}" >> "${GITHUB_OUTPUT}"
    echo "Wrote the findings to ${sarif}"
else
    rm -f "${sarif}"
fi
exit 0
