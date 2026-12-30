#!/bin/sh
# The sandbox's PID 1 before systemd: enables every cgroup controller under the container's root
# cgroup, then starts systemd. Done later by systemd, the enable fails whenever a `docker exec`
# process sits in the root cgroup at that moment (cgroup v2 lets no domain controller be enabled
# over a cgroup that holds processes), and the inner Docker then can't set a memory limit. The
# root's processes move into a child first, as moby's dind and kind do; an exec that joins the
# root meanwhile fails the enable, so it moves and retries.
mkdir -p /sys/fs/cgroup/init
for _ in $(seq 50); do
    xargs -rn1 < /sys/fs/cgroup/cgroup.procs > /sys/fs/cgroup/init/cgroup.procs 2>/dev/null
    if sed -e 's/ / +/g' -e 's/^/+/' < /sys/fs/cgroup/cgroup.controllers > /sys/fs/cgroup/cgroup.subtree_control; then
        exec /sbin/init
    fi
    sleep 0.1
done
echo "init.sh: cannot enable the cgroup controllers" >&2
exit 1
