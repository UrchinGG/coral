#!/usr/bin/env bash
# Turns the optional fast CI runner on or off. It is a libvirt VM on a developer's machine.
#
# While it is on, the TEST_RUNNER repository variable sends the test job to it. The variable is
# set only once the runner is online and removed before it stops, because a job sent to an
# offline runner waits in the queue.
#
# Usage: .github/fast-runner.sh on | off | off --now | status
#   off        lets the test jobs already sent here finish first
#   off --now  stops at once; a test job running here fails and has to be re-run
set -euo pipefail

repo=${FAST_RUNNER_REPO:-UrchinGG/coral}
vm=${FAST_RUNNER_VM:-ci-fast}
runner=${FAST_RUNNER_NAME:-fast-1}
label=fast
online_wait_secs=180
export LIBVIRT_DEFAULT_URI=qemu:///system

vm_state() { LC_ALL=C virsh domstate "$vm" 2>/dev/null | head -n 1 || true; }

runner_status() {
    gh api --paginate "repos/$repo/actions/runners" \
        --jq ".runners[] | select(.name == \"$runner\") | .status"
}

variable() {
    gh api --paginate "repos/$repo/actions/variables" \
        --jq '.variables[] | select(.name == "TEST_RUNNER") | .value'
}

unroute() {
    if [ -n "$(variable)" ]; then
        gh variable delete TEST_RUNNER -R "$repo"
    fi
}

# Unfinished jobs that were sent to this runner, whether queued or running.
pending_jobs() {
    local status ids id
    for status in queued in_progress; do
        ids=$(gh api --paginate "repos/$repo/actions/runs?status=$status&per_page=100" \
            --jq '.workflow_runs[].id') || return 1
        for id in $ids; do
            gh api --paginate "repos/$repo/actions/runs/$id/jobs" \
                --jq ".jobs[] | select(.status != \"completed\" and (.labels | index(\"$label\"))) | .html_url" \
                || return 1
        done
    done
}

on() {
    if [ -z "$(vm_state)" ]; then
        echo "There is no VM called $vm." >&2
        exit 1
    fi
    [ "$(vm_state)" = running ] || virsh start "$vm"
    echo "Waiting for $runner to come online."
    local deadline=$((SECONDS + online_wait_secs))
    until [ "$(runner_status)" = online ]; do
        if [ "$SECONDS" -ge "$deadline" ]; then
            echo "$runner is not online after ${online_wait_secs}s; test jobs stay on the other runners." >&2
            exit 1
        fi
        sleep 5
    done
    gh variable set TEST_RUNNER -R "$repo" --body "[\"self-hosted\",\"$label\"]"
    echo "On: new test jobs go to $runner."
}

off() {
    unroute
    echo "New test jobs go to the other runners."
    if [ "${1:-}" != --now ] && [ "$(vm_state)" = running ]; then
        # A job created just before the variable went away can take a moment to show up.
        local idle=0 jobs
        while [ "$idle" -lt 2 ]; do
            jobs=$(pending_jobs)
            if [ -z "$jobs" ]; then
                idle=$((idle + 1))
            else
                idle=0
                printf 'Waiting for:\n%s\n' "$jobs"
            fi
            sleep 10
        done
    fi
    [ "$(vm_state)" != running ] || virsh shutdown "$vm"
    echo "Off."
}

status() {
    local state online value
    state=$(vm_state)
    online=$(runner_status)
    value=$(variable)
    echo "VM $vm: ${state:-not created}"
    echo "Runner $runner: ${online:-not registered}"
    echo "TEST_RUNNER: ${value:-not set, test jobs use the other runners}"
}

case "${1:-} ${2:-}" in
    "on ") on ;;
    "off ") off ;;
    "off --now") off --now ;;
    "status ") status ;;
    *)
        echo "Usage: $0 on | off | off --now | status" >&2
        exit 2
        ;;
esac
