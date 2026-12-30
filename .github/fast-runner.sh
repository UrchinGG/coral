#!/usr/bin/env bash
# Turns the optional fast CI runner on or off. It is a libvirt VM on a developer's machine.
#
# While it is on, the TEST_RUNNER repository variable sends the test job to it. The variable is
# set only once the runner is online and removed before it stops, because a job sent to an
# offline runner waits in the queue.
#
# Usage: .github/fast-runner.sh on | off | off --now | status | watch
#   off        lets the test jobs already sent here finish first
#   off --now  stops at once; a test job running here fails and has to be re-run
#   watch      waits until this machine shuts down or suspends, does off --now and exits; meant for
#              a systemd user unit with Restart=always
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
    local value
    value=$(variable) || return 1
    [ -z "$value" ] || gh variable delete TEST_RUNNER -R "$repo"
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

# After a crash or power cut the variable is still set while the VM is not running.
clear_stale() {
    until [ "$(vm_state)" = running ] || (unroute); do
        sleep 10
    done
}

# Runs under systemd-inhibit, which holds the shutdown or suspend back for a few seconds. Stopping later,
# from a unit's ExecStop, could be too late: gh needs the network and the desktop keyring.
wait_for_power_down() {
    clear_stale &
    grep -q -m 1 -E 'PrepareFor(Shutdown|Sleep) \(true' < <(
        gdbus monitor --system --dest org.freedesktop.login1 --object-path /org/freedesktop/login1
    )
    off --now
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
    "watch ")
        exec systemd-inhibit --what=shutdown:sleep --mode=delay --who="Fast CI runner" \
            --why="Sending CI jobs back to the other runners" "$0" wait-for-power-down
        ;;
    "wait-for-power-down ") wait_for_power_down ;;
    *)
        echo "Usage: $0 on | off | off --now | status | watch" >&2
        exit 2
        ;;
esac
