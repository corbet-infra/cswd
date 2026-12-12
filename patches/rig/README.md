# SeaweedFS rig builds (NOT for the cold boxes)

`master-hang-hook.patch` makes a master alive-but-silent on demand: while the file named by `WEED_RIG_MASTER_HANG` contains the master process's pid, its
GetMasterConfiguration, its heartbeat stream and `/cluster/status` block, while the process, its connections, gRPC keepalive and
raft heartbeats keep running. That is the state box-1 was in on 2026-11-12 (systemd `active`, HTTP dead, volume servers still on its
stream). A SIGSTOP is not a substitute: it also stops the transport, so gRPC keepalive ends the stream after ~80 s.

Build (any machine with Go): take the source archive named by `patches/seaweedfs.pin`, apply the production patches you want to
compare and `master-hang-hook.patch` on top, and build `./weed` as `.ci/release-build.sh` does (static, `CGO_ENABLED=0`):

    . patches/seaweedfs.pin && curl -fsSL -o src.tgz "$source_url" && echo "$source_sha256  src.tgz" | sha256sum -c -
    mkdir src && tar -xzf src.tgz -C src --strip-components=1 && cd src
    for p in $patches; do git apply -p1 ../patches/$p.patch; done
    git apply -p1 ../patches/rig/master-hang-hook.patch
    CGO_ENABLED=0 go build -trimpath -o weed-hooked ./weed

Use the hooked build for the masters of a loopback rig only; never copy it to a box.

`rig.sh` starts three masters (the hooked build) and two volume servers (the build under test) as transient user units and runs `pinned`, `check`, `sigstop` and
`guard`; the header of the script lists what each does and which environment variables it needs. Measured 2026-11-13: with the
first seed master hung, the 4.51-cw1 volume servers never register (the leader sees 0 nodes, 0 of 10 writes for 150 s); the 4.51-cw2 ones register with the leader
86 s after their start (10 s bounded start-up check, 65 s until the stream is dropped, redial) and 10 of 10 writes succeed.
